//! Error recovery for `throw_on_error: false` (KaTeX's `throwOnError`).
//!
//! # Model
//!
//! * **Strict errors are the source of truth.** Every recoverable problem is first written as the
//!   `ParseError` that strict mode returns. With `throw_on_error: true` that error is returned
//!   unchanged (same message, same location), so strict output never depends on this module.
//! * **Tolerant mode records the same error and continues.** With `throw_on_error: false` the
//!   error becomes a [`ParseDiagnostic`] (kind, message, byte span) and the caller substitutes a
//!   fallback: a red literal of the offending source ([`Parser::error_literal`]), a red `\square`
//!   placeholder for a missing argument ([`Parser::placeholder_with_reserve`]), or a neutral value
//!   such as [`Parser::fallback_size`]. Call sites express this with [`Parser::tolerate`] /
//!   [`MacroExpander::tolerate`]:
//!
//!   ```ignore
//!   parser.tolerate(RecoveryKind::InvalidScript, ParseError::new("Double superscript", Some(&tok)), None)?;
//!   // fallback, written once
//!   ```
//!
//! * **One sink.** [`Recovery`] holds the policy (`tolerant`, sanitised error colour) and the
//!   diagnostics. It lives in the [`MacroExpander`], so the expander and the parser (through
//!   `parser.gullet`) record into the same list, in the order the problems are found. A diagnostic
//!   identical in kind and span to the previous one is dropped: one problem, one diagnostic.
//! * **Sync points.** Recovery must not let one broken construct swallow the rest of a table. The
//!   [`Boundary`] classifier names the tokens that end an argument, a row, a group or an
//!   environment; each recovery site uses one of the named predicates built on it. When the input
//!   leaves a `{` open ([`Recovery::unbalanced_braces`]), braced groups are scanned ahead
//!   ([`MacroExpander::scan_balanced`]) and an unclosed group is cut at its first sync point (`&`,
//!   `\\`, `\end`, a stray `\right`) outside nested environments and `\left..\right` pairs.
//! * **Hard limits are never recovered.** Recursion depth, expansion count and allocation budget
//!   errors ([`ParseError::is_hard_resource_limit`]) are returned as `Err` in both modes. Error
//!   nodes built near the depth limit degrade to a flat `TextOrd` so recovery cannot itself exceed
//!   the structural depth budget.

use std::ops::Range;

use ratex_lexer::token::{SourceLocation, Token};

use crate::error::{ParseDiagnostic, ParseError, ParseOptions, ParseResult, RecoveryKind};
use crate::macro_expander::MacroExpander;
use crate::parse_node::{ArrayTag, Mode, ParseNode, ProofBranch};
use crate::parser::Parser;
use crate::stack_safety::parse_nodes_logical_depth;

const DEFAULT_ERROR_COLOR: &str = "#cc0000";

// ── Policy and diagnostic sink ──────────────────────────────────────────────

/// Recovery policy and diagnostic sink, owned by the [`MacroExpander`].
pub(crate) struct Recovery<'a> {
    tolerant: bool,
    /// `ParseOptions::error_color`, sanitised once.
    error_color: String,
    /// Tolerant mode and the input leaves a `{` open: braced groups are checked ahead for their
    /// closing brace and cut at the first sync point when they have none.
    unbalanced_braces: bool,
    /// Source the token locations refer to, for span clamping.
    input: &'a str,
    /// Offset of `input` inside the string the caller passed (outer `$…$` stripped).
    base_offset: usize,
    diagnostics: Vec<ParseDiagnostic>,
}

impl<'a> Recovery<'a> {
    /// Strict policy: every error is returned.
    pub(crate) fn strict(input: &'a str) -> Self {
        Self {
            tolerant: false,
            error_color: DEFAULT_ERROR_COLOR.to_string(),
            unbalanced_braces: false,
            input,
            base_offset: 0,
            diagnostics: Vec::new(),
        }
    }

    pub(crate) fn new(options: &ParseOptions, input: &'a str) -> Self {
        let tolerant = !options.throw_on_error;
        Self {
            tolerant,
            error_color: sanitize_error_color(&options.error_color),
            unbalanced_braces: tolerant && has_unclosed_brace(input),
            ..Self::strict(input)
        }
    }

    pub(crate) fn set_base_offset(&mut self, base_offset: usize) {
        self.base_offset = base_offset;
    }

    pub(crate) fn is_tolerant(&self) -> bool {
        self.tolerant
    }

    pub(crate) fn error_color(&self) -> &str {
        &self.error_color
    }

    pub(crate) fn unbalanced_braces(&self) -> bool {
        self.unbalanced_braces
    }

    /// Record a diagnostic. `loc: None` anchors it at the end of the input.
    ///
    /// A diagnostic with the same kind and span as the previous one is dropped: one problem can be
    /// reported by both the expander and a function handler (`\char` without a number, say).
    pub(crate) fn record(
        &mut self,
        kind: RecoveryKind,
        message: impl Into<String>,
        loc: Option<&SourceLocation>,
    ) {
        let span = self.span(loc);
        if self
            .diagnostics
            .last()
            .is_some_and(|d| d.kind == kind && d.span == span)
        {
            return;
        }
        self.diagnostics.push(ParseDiagnostic {
            kind,
            message: message.into(),
            span,
        });
    }

    /// Strict: return `err`. Tolerant: record it (at `loc`, else `err.loc`, else end of input)
    /// and return `Ok(())` so the caller can continue with its fallback. Hard resource limits are
    /// returned in both modes.
    pub(crate) fn tolerate(
        &mut self,
        kind: RecoveryKind,
        err: ParseError,
        loc: Option<&SourceLocation>,
    ) -> ParseResult<()> {
        if !self.tolerant || err.is_hard_resource_limit() {
            return Err(err);
        }
        let loc = loc.or(err.loc.as_ref()).cloned();
        self.record(kind, err.message, loc.as_ref());
        Ok(())
    }

    pub(crate) fn has_diagnostics(&self) -> bool {
        !self.diagnostics.is_empty()
    }

    pub(crate) fn take_diagnostics(&mut self) -> Vec<ParseDiagnostic> {
        std::mem::take(&mut self.diagnostics)
    }

    /// Byte span in the caller's string: clamped to the input, widened to UTF-8 boundaries,
    /// shifted by `base_offset`. No location means the end of the input.
    fn span(&self, loc: Option<&SourceLocation>) -> Range<usize> {
        let input = self.input;
        let len = input.len();
        let Some(loc) = loc else {
            let pos = self.base_offset + len;
            return pos..pos;
        };
        let mut s = loc.start.min(len);
        let mut e = loc.end.min(len).max(s);
        while s > 0 && !input.is_char_boundary(s) {
            s -= 1;
        }
        while e < len && !input.is_char_boundary(e) {
            e += 1;
        }
        if e < s {
            e = s;
        }
        (self.base_offset + s)..(self.base_offset + e)
    }
}

fn sanitize_error_color(color: &str) -> String {
    let trimmed = color.trim();
    if trimmed.is_empty() {
        return DEFAULT_ERROR_COLOR.to_string();
    }
    if ratex_types::color::Color::parse(trimmed).is_some() {
        if trimmed.len() == 6 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            format!("#{}", trimmed)
        } else {
            trimmed.to_string()
        }
    } else {
        DEFAULT_ERROR_COLOR.to_string()
    }
}

/// Whether `input` leaves a `{` open at the end. Only then does tolerant parsing pay for checking
/// every group ahead of time.
fn has_unclosed_brace(input: &str) -> bool {
    let mut lexer = ratex_lexer::Lexer::new(input);
    let mut depth: i64 = 0;
    loop {
        let span = lexer.next_span();
        if span.is_eof {
            return depth > 0;
        }
        match span.text {
            "{" => depth += 1,
            "}" => depth = (depth - 1).max(0),
            _ => {}
        }
    }
}

// ── Parser and expander entry points ────────────────────────────────────────

impl Parser<'_> {
    pub(crate) fn is_tolerant(&self) -> bool {
        self.gullet.recovery.is_tolerant()
    }

    /// See [`Recovery::tolerate`]. With neither `loc` nor `err.loc`, the diagnostic is anchored at
    /// the lookahead token (end of input when there is none).
    pub(crate) fn tolerate(
        &mut self,
        kind: RecoveryKind,
        err: ParseError,
        loc: Option<&SourceLocation>,
    ) -> ParseResult<()> {
        let loc = loc
            .or(err.loc.as_ref())
            .or_else(|| self.lookahead_loc())
            .cloned();
        self.gullet.recovery.tolerate(kind, err, loc.as_ref())
    }

    /// Record a diagnostic for a recovery that has no strict-mode error. `loc: None` anchors it at
    /// the lookahead token (end of input when there is none).
    pub(crate) fn record_diagnostic(
        &mut self,
        kind: RecoveryKind,
        message: impl Into<String>,
        loc: Option<&SourceLocation>,
    ) {
        let loc = loc.or_else(|| self.lookahead_loc()).cloned();
        self.gullet.recovery.record(kind, message, loc.as_ref());
    }

    pub(crate) fn error_color(&self) -> String {
        self.gullet.recovery.error_color().to_string()
    }

    /// The source text of a failed construct, as red upright text. Near the depth limit this is a
    /// flat `TextOrd` of the first character, so recovery adds no nesting.
    pub(crate) fn error_literal(&self, raw_text: &str, loc: Option<SourceLocation>) -> ParseNode {
        if self.depth_budget().remaining() >= 2 {
            let body: Vec<ParseNode> = raw_text
                .chars()
                .map(|ch| ParseNode::TextOrd {
                    mode: Mode::Text,
                    text: ch.to_string(),
                    loc: None,
                })
                .collect();
            ParseNode::Color {
                mode: self.mode,
                color: self.error_color(),
                body: vec![ParseNode::Text {
                    mode: self.mode,
                    body,
                    font: None,
                    loc: None,
                }],
                loc,
            }
        } else {
            ParseNode::TextOrd {
                mode: self.mode,
                text: raw_text.chars().next().unwrap_or('?').to_string(),
                loc,
            }
        }
    }

    /// A red `\square` standing in for a missing argument (`?` in text mode), keeping
    /// `extra_depth` levels of the depth budget free for the node the placeholder is wrapped in;
    /// otherwise a flat `?`.
    pub(crate) fn placeholder_with_reserve(
        &self,
        loc: Option<SourceLocation>,
        extra_depth: usize,
    ) -> ParseNode {
        if self.mode == Mode::Math
            && self.depth_budget().remaining() >= 1usize.saturating_add(extra_depth)
        {
            ParseNode::Color {
                mode: Mode::Math,
                color: self.error_color(),
                body: vec![ParseNode::MathOrd {
                    mode: Mode::Math,
                    text: "\\square".to_string(),
                    loc: None,
                }],
                loc,
            }
        } else {
            ParseNode::TextOrd {
                mode: self.mode,
                text: "?".to_string(),
                loc,
            }
        }
    }

    /// Size used in place of an invalid size argument.
    pub(crate) fn fallback_size(&self) -> ParseNode {
        ParseNode::Size {
            mode: self.mode,
            value: crate::parse_node::Measurement {
                number: 0.4,
                unit: "pt".to_string(),
            },
            is_blank: false,
            loc: None,
        }
    }

    /// Flatten synthetic recovery `Color` wrappers sitting at a legal AST depth (`depth <= limit`)
    /// whose extra `Color` / `Text` layers would push the final tree past `limit`.
    ///
    /// Some enclosing AST nodes (`SupSub`, `GenFrac` from `\over`, `Array`, `CdArrow`, `Tag`,
    /// `Styling`) add structural depth after their child expression has already been parsed, so
    /// `DepthBudget::remaining()` at construction time can overestimate the headroom by one or two
    /// levels. Walking the finished tree iteratively (only when diagnostics were recorded) keeps
    /// every legal-depth recovery within `limit` while leaving genuinely over-deep trees
    /// (`depth > limit`) untouched for `validate_parse_nodes` to reject.
    pub(crate) fn clamp_recovery_depth(&self, nodes: &mut [ParseNode], limit: usize) {
        if !self.gullet.recovery.has_diagnostics() {
            return;
        }
        let error_color = self.gullet.recovery.error_color();
        clamp_nodes_recovery_depth(nodes, error_color, limit, 0);
    }
}

fn synthetic_error_text_first_char(body: &[ParseNode]) -> Option<char> {
    let body = match body {
        [ParseNode::OrdGroup { body, .. }] => body.as_slice(),
        other => other,
    };
    let [ParseNode::Text {
        body: text_body,
        font: None,
        ..
    }] = body
    else {
        return None;
    };
    let is_flat = text_body.iter().all(|n| {
        matches!(
            n,
            ParseNode::TextOrd { .. }
                | ParseNode::MathOrd { .. }
                | ParseNode::Atom { .. }
                | ParseNode::SpacingNode { .. }
        )
    });
    if !is_flat {
        return None;
    }
    Some(
        text_body
            .iter()
            .find_map(|n| n.symbol_text().and_then(|s| s.chars().next()))
            .unwrap_or('?'),
    )
}

fn clamp_nodes_recovery_depth(
    roots: &mut [ParseNode],
    error_color: &str,
    limit: usize,
    start_depth: usize,
) {
    enum WorkItem<'a> {
        Node {
            node: &'a mut ParseNode,
            depth: usize,
            suppress_group_cost: bool,
        },
        Proof {
            branch: &'a mut ProofBranch,
            depth: usize,
        },
    }

    fn push_slice<'a>(stack: &mut Vec<WorkItem<'a>>, slice: &'a mut [ParseNode], depth: usize) {
        for node in slice.iter_mut().rev() {
            stack.push(WorkItem::Node {
                node,
                depth,
                suppress_group_cost: false,
            });
        }
    }

    let mut stack = Vec::new();
    push_slice(&mut stack, roots, start_depth);

    while let Some(item) = stack.pop() {
        match item {
            WorkItem::Proof { branch, depth } => {
                let child_depth = depth + 1;
                push_slice(&mut stack, &mut branch.conclusion, child_depth);
                if let Some(lbl) = branch.left_label.as_mut() {
                    push_slice(&mut stack, lbl, child_depth);
                }
                if let Some(lbl) = branch.right_label.as_mut() {
                    push_slice(&mut stack, lbl, child_depth);
                }
                for premise in branch.premises.iter_mut().rev() {
                    stack.push(WorkItem::Proof {
                        branch: premise,
                        depth: child_depth,
                    });
                }
            }
            WorkItem::Node {
                node,
                depth,
                suppress_group_cost,
            } => {
                if depth <= limit {
                    if let ParseNode::Color {
                        mode,
                        color,
                        body,
                        loc,
                    } = node
                    {
                        if color == error_color {
                            let is_placeholder = matches!(
                                body.as_slice(),
                                [ParseNode::MathOrd { text, loc: None, .. }] if text == "\\square"
                            );
                            if is_placeholder && depth + 1 > limit {
                                *node = ParseNode::TextOrd {
                                    mode: *mode,
                                    text: "?".to_string(),
                                    loc: loc.take(),
                                };
                                continue;
                            }
                            if let Some(ch) = synthetic_error_text_first_char(body) {
                                if depth + 1 + parse_nodes_logical_depth(body) > limit {
                                    *node = ParseNode::TextOrd {
                                        mode: *mode,
                                        text: ch.to_string(),
                                        loc: loc.take(),
                                    };
                                    continue;
                                }
                            }
                        }
                    }
                }

                match node {
                    ParseNode::Atom { .. }
                    | ParseNode::MathOrd { .. }
                    | ParseNode::TextOrd { .. }
                    | ParseNode::OpToken { .. }
                    | ParseNode::AccentToken { .. }
                    | ParseNode::SpacingNode { .. }
                    | ParseNode::ColorToken { .. }
                    | ParseNode::Size { .. }
                    | ParseNode::DelimSizing { .. }
                    | ParseNode::LeftRightRight { .. }
                    | ParseNode::Middle { .. }
                    | ParseNode::Rule { .. }
                    | ParseNode::Kern { .. }
                    | ParseNode::Environment { .. }
                    | ParseNode::Cr { .. }
                    | ParseNode::Infix { .. }
                    | ParseNode::Internal { .. }
                    | ParseNode::Verb { .. }
                    | ParseNode::Url { .. }
                    | ParseNode::Raw { .. }
                    | ParseNode::NoNumber { .. }
                    | ParseNode::IncludeGraphics { .. } => {}

                    ParseNode::OrdGroup { body, .. } => {
                        let child_depth = if suppress_group_cost {
                            depth
                        } else {
                            depth + 1
                        };
                        push_slice(&mut stack, body, child_depth);
                    }
                    ParseNode::SupSub { base, sup, sub, .. } => {
                        if let Some(sub) = sub.as_deref_mut() {
                            stack.push(WorkItem::Node {
                                node: sub,
                                depth: depth + 1,
                                suppress_group_cost: true,
                            });
                        }
                        if let Some(sup) = sup.as_deref_mut() {
                            stack.push(WorkItem::Node {
                                node: sup,
                                depth: depth + 1,
                                suppress_group_cost: true,
                            });
                        }
                        if let Some(base) = base.as_deref_mut() {
                            stack.push(WorkItem::Node {
                                node: base,
                                depth,
                                suppress_group_cost: false,
                            });
                        }
                    }
                    ParseNode::GenFrac { numer, denom, .. } => {
                        stack.push(WorkItem::Node {
                            node: denom,
                            depth: depth + 1,
                            suppress_group_cost: true,
                        });
                        stack.push(WorkItem::Node {
                            node: numer,
                            depth: depth + 1,
                            suppress_group_cost: true,
                        });
                    }
                    ParseNode::Sqrt { body, index, .. } => {
                        if let Some(index) = index.as_deref_mut() {
                            stack.push(WorkItem::Node {
                                node: index,
                                depth: depth + 1,
                                suppress_group_cost: true,
                            });
                        }
                        stack.push(WorkItem::Node {
                            node: body,
                            depth: depth + 1,
                            suppress_group_cost: true,
                        });
                    }
                    ParseNode::Accent { base, .. } | ParseNode::AccentUnder { base, .. } => {
                        stack.push(WorkItem::Node {
                            node: base,
                            depth: depth + 1,
                            suppress_group_cost: true,
                        });
                    }
                    ParseNode::Op {
                        body: Some(body), ..
                    } => {
                        push_slice(&mut stack, body, depth + 1);
                    }
                    ParseNode::Op { body: None, .. } => {}
                    ParseNode::OperatorName { body, .. }
                    | ParseNode::Text { body, .. }
                    | ParseNode::Color { body, .. }
                    | ParseNode::Styling { body, .. }
                    | ParseNode::Sizing { body, .. }
                    | ParseNode::LeftRight { body, .. }
                    | ParseNode::Phantom { body, .. }
                    | ParseNode::MClass { body, .. }
                    | ParseNode::Href { body, .. }
                    | ParseNode::HBox { body, .. }
                    | ParseNode::Pmb { body, .. }
                    | ParseNode::Html { body, .. } => {
                        push_slice(&mut stack, body, depth + 1);
                    }
                    ParseNode::Font { body, .. }
                    | ParseNode::Overline { body, .. }
                    | ParseNode::Underline { body, .. }
                    | ParseNode::VPhantom { body, .. }
                    | ParseNode::Smash { body, .. }
                    | ParseNode::HorizBrace { base: body, .. }
                    | ParseNode::Enclose { body, .. }
                    | ParseNode::Lap { body, .. }
                    | ParseNode::RaiseBox { body, .. }
                    | ParseNode::VCenter { body, .. } => {
                        stack.push(WorkItem::Node {
                            node: body,
                            depth: depth + 1,
                            suppress_group_cost: true,
                        });
                    }
                    ParseNode::Array { body, tags, .. } => {
                        if let Some(tags) = tags {
                            for tag in tags.iter_mut().rev() {
                                if let ArrayTag::Explicit(nodes) = tag {
                                    push_slice(&mut stack, nodes, depth + 1);
                                }
                            }
                        }
                        for row in body.iter_mut().rev() {
                            push_slice(&mut stack, row, depth + 1);
                        }
                    }
                    ParseNode::MathChoice {
                        display,
                        text,
                        script,
                        scriptscript,
                        ..
                    } => {
                        push_slice(&mut stack, scriptscript, depth + 1);
                        push_slice(&mut stack, script, depth + 1);
                        push_slice(&mut stack, text, depth + 1);
                        push_slice(&mut stack, display, depth + 1);
                    }
                    ParseNode::XArrow { body, below, .. } => {
                        if let Some(below) = below.as_deref_mut() {
                            stack.push(WorkItem::Node {
                                node: below,
                                depth: depth + 1,
                                suppress_group_cost: true,
                            });
                        }
                        stack.push(WorkItem::Node {
                            node: body,
                            depth: depth + 1,
                            suppress_group_cost: true,
                        });
                    }
                    ParseNode::Tag { body, tag, .. } => {
                        push_slice(&mut stack, tag, depth + 1);
                        push_slice(&mut stack, body, depth + 1);
                    }
                    ParseNode::HtmlMathMl { html, mathml, .. } => {
                        push_slice(&mut stack, mathml, depth + 1);
                        push_slice(&mut stack, html, depth + 1);
                    }
                    ParseNode::CdLabel { label, .. } => {
                        stack.push(WorkItem::Node {
                            node: label,
                            depth: depth + 1,
                            suppress_group_cost: true,
                        });
                    }
                    ParseNode::CdLabelParent { fragment, .. } => {
                        stack.push(WorkItem::Node {
                            node: fragment,
                            depth: depth + 1,
                            suppress_group_cost: true,
                        });
                    }
                    ParseNode::CdArrow {
                        label_above,
                        label_below,
                        ..
                    } => {
                        if let Some(label) = label_below.as_deref_mut() {
                            stack.push(WorkItem::Node {
                                node: label,
                                depth: depth + 1,
                                suppress_group_cost: true,
                            });
                        }
                        if let Some(label) = label_above.as_deref_mut() {
                            stack.push(WorkItem::Node {
                                node: label,
                                depth: depth + 1,
                                suppress_group_cost: true,
                            });
                        }
                    }
                    ParseNode::ProofTree { tree, .. } => {
                        stack.push(WorkItem::Proof {
                            branch: tree,
                            depth,
                        });
                    }
                }
            }
        }
    }
}

impl MacroExpander<'_> {
    pub(crate) fn is_tolerant(&self) -> bool {
        self.recovery.is_tolerant()
    }

    /// See [`Recovery::tolerate`].
    pub(crate) fn tolerate(
        &mut self,
        kind: RecoveryKind,
        err: ParseError,
        loc: Option<&SourceLocation>,
    ) -> ParseResult<()> {
        self.recovery.tolerate(kind, err, loc)
    }

    /// Record a diagnostic for a recovery that has no strict-mode error.
    pub(crate) fn record_diagnostic(
        &mut self,
        kind: RecoveryKind,
        message: impl Into<String>,
        loc: &SourceLocation,
    ) {
        self.recovery.record(kind, message, Some(loc));
    }
}

// ── Sync points ─────────────────────────────────────────────────────────────

/// Tokens at which recovery may stop or cut a broken construct.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Boundary {
    /// `&`
    CellSep,
    /// `\\`, `\cr`, `\newline`
    RowSep,
    /// `\end`
    EnvEnd,
    /// `\right`
    RightDelim,
    /// `}`, `\endgroup`
    GroupEnd,
    /// `\)`, `\]`
    MathClose,
    /// End of input (or of a scanned argument).
    Eof,
}

pub(crate) fn boundary(text: &str) -> Option<Boundary> {
    Some(match text {
        "&" => Boundary::CellSep,
        "\\\\" | "\\cr" | "\\newline" => Boundary::RowSep,
        "\\end" => Boundary::EnvEnd,
        "\\right" => Boundary::RightDelim,
        "}" | "\\endgroup" => Boundary::GroupEnd,
        "\\)" | "\\]" => Boundary::MathClose,
        "EOF" => Boundary::Eof,
        _ => return None,
    })
}

/// A token that cannot start (or continue) a macro argument: the argument is missing.
/// Every boundary except the math-mode closers.
pub(crate) fn ends_argument(text: &str) -> bool {
    boundary(text).is_some_and(|b| b != Boundary::MathClose)
}

/// A point where an unclosed `{` is cut so that it does not swallow the following cells, rows or
/// the end of its environment.
pub(crate) fn is_sync_point(text: &str) -> bool {
    matches!(
        boundary(text),
        Some(Boundary::CellSep | Boundary::RowSep | Boundary::EnvEnd | Boundary::RightDelim)
    )
}

/// A function token that tolerant mode leaves in place instead of taking it as the argument of
/// the preceding command (`\frac\\`, `\sqrt\end{…}`). Only reached for function names, so `&` and
/// `\cr` (a macro) never get here.
pub(crate) fn stops_bare_function_arg(text: &str) -> bool {
    matches!(
        boundary(text),
        Some(Boundary::RowSep | Boundary::EnvEnd | Boundary::RightDelim | Boundary::MathClose)
    )
}

/// A token that ends an expression in [`Parser::parse_expression`].
/// Replaces `END_OF_EXPRESSION` in `parser.rs` (`}`, `\endgroup`, `\end`, `\right`, `&`).
pub(crate) fn ends_expression(text: &str) -> bool {
    matches!(
        boundary(text),
        Some(Boundary::CellSep | Boundary::EnvEnd | Boundary::RightDelim | Boundary::GroupEnd)
    )
}

/// Any structural boundary token that tolerant mode refuses to consume as a delimiter argument
/// (`\left`, `\right`, `\middle`, `\big*`). Replaces the inline boundary check in
/// `Parser::parse_delimiter_group`.
pub(crate) fn stops_delimiter_arg(text: &str) -> bool {
    boundary(text).is_some()
}

/// A closing boundary that terminates an array body in tolerant mode when `\end` is missing
/// (replaces the inline `"EOF" | "}" | "\\endgroup" | "\\right"` list in `parse_array`).
pub(crate) fn ends_array_body_tolerant(text: &str) -> bool {
    matches!(
        boundary(text),
        Some(Boundary::Eof | Boundary::GroupEnd | Boundary::RightDelim)
    )
}

/// A closing or cell boundary that terminates a `prooftree` body in tolerant mode when `\end` is
/// missing (replaces the inline `EOF | "}" | "\\endgroup" | "\\right" | "&"` list in
/// `parse_prooftree`).
pub(crate) fn ends_prooftree_tolerant(text: &str) -> bool {
    matches!(
        boundary(text),
        Some(Boundary::Eof | Boundary::GroupEnd | Boundary::RightDelim | Boundary::CellSep)
    )
}

/// A boundary token pushed back rather than consumed while recovering from a malformed optional
/// `[l|c|r]` alignment in starred matrix environments (replaces the inline
/// `EOF | "}" | "\\end" | "\\\\" | "&"` lists in `handle_matrix`, also preserving `\endgroup`,
/// `\cr`, and `\newline`).
pub(crate) fn ends_matrix_align_opt(text: &str) -> bool {
    matches!(
        boundary(text),
        Some(
            Boundary::Eof
                | Boundary::GroupEnd
                | Boundary::EnvEnd
                | Boundary::RowSep
                | Boundary::CellSep
        )
    )
}

/// How [`MacroExpander::scan_balanced`] chooses a sync point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyncPolicy {
    /// First [`is_sync_point`] token outside nested environments (ignoring `\right` tokens matched
    /// to an inner `\left`).
    Normal,
    /// The argument of `\begin` / `\end`: additionally the first token at the top brace level
    /// that cannot be part of an environment name (`matrix`, `align*`).
    EnvName,
}

/// Result of [`MacroExpander::scan_balanced`].
pub(crate) struct BalancedScan {
    /// Tokens after the opening `{`, in source order, without the closing `}`.
    pub(crate) tokens: Vec<Token>,
    /// The matching `}` or, if the group is unclosed, the EOF token (which is left in the stream).
    pub(crate) end: Token,
    /// Brace depth still open at EOF (0 when the group was closed).
    pub(crate) open: i32,
    /// Unclosed group only: the first sync point, as an index into `tokens` and the brace depth
    /// there.
    pub(crate) cut: Option<(usize, i32)>,
}

/// Tracks, while an unclosed brace is being scanned, the first sync point that sits outside any
/// nested `\begin..\end` (ignoring `\right` tokens matched to an inner `\left`).
#[derive(Default)]
struct SyncTracker {
    env_depth: i32,
    left_depth: i32,
    point: Option<(usize, i32)>,
}

impl SyncTracker {
    fn observe(&mut self, text: &str, at: usize, depth: i32) {
        match text {
            "\\begin" => self.env_depth += 1,
            "\\end" if self.env_depth > 0 => self.env_depth -= 1,
            "\\left" => self.left_depth += 1,
            "\\right" if self.left_depth > 0 => self.left_depth -= 1,
            t if is_sync_point(t) && self.env_depth == 0 && self.point.is_none() => {
                self.point = Some((at, depth));
            }
            _ => {}
        }
    }
}

/// A single character that may appear in an environment name (`matrix`, `align*`).
fn is_env_name_token(text: &str) -> bool {
    let mut chars = text.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if c.is_ascii_alphanumeric() || c == '*')
}

impl MacroExpander<'_> {
    /// Scan the body of a braced group whose `{` has just been consumed, up to the matching `}`
    /// or the end of input, without expanding anything. Records the first sync point (see
    /// [`SyncPolicy`]) so an unclosed group can be cut there.
    pub(crate) fn scan_balanced(&mut self, policy: SyncPolicy) -> BalancedScan {
        let mut tokens = Vec::new();
        let mut depth: i32 = 1;
        let mut tracker = SyncTracker::default();
        loop {
            let tok = self.pop_token();
            if tok.is_eof() {
                self.push_token(tok.clone());
                let cut = tracker.point.filter(|&(at, _)| at < tokens.len());
                return BalancedScan {
                    tokens,
                    end: tok,
                    open: depth,
                    cut,
                };
            }
            tracker.observe(&tok.text, tokens.len(), depth);
            if policy == SyncPolicy::EnvName
                && depth == 1
                && tracker.point.is_none()
                && tok.text != "}"
                && !is_env_name_token(&tok.text)
            {
                tracker.point = Some((tokens.len(), depth));
            }
            if tok.text == "{" {
                depth += 1;
            } else if tok.text == "}" {
                depth -= 1;
                if depth == 0 {
                    return BalancedScan {
                        tokens,
                        end: tok,
                        open: 0,
                        cut: None,
                    };
                }
            }
            tokens.push(tok);
        }
    }

    /// Cut an unclosed group at its sync point: the sync token and everything after it go back
    /// to the stream, `open` closing braces are appended to `tokens`, and the problem is
    /// recorded. Returns the sync token.
    pub(crate) fn cut_at_sync_point(
        &mut self,
        tokens: &mut Vec<Token>,
        (at, open): (usize, i32),
    ) -> Token {
        let rest = tokens.split_off(at);
        let sync = rest[0].clone();
        for t in rest.into_iter().rev() {
            self.push_token(t);
        }
        self.record_diagnostic(
            RecoveryKind::UnclosedBrace,
            format!("Unclosed '{{' before '{}'", sync.text),
            &sync.loc,
        );
        for _ in 0..open {
            tokens.push(Token::new("}", sync.loc.start, sync.loc.start));
        }
        sync
    }

    /// Called right after a `{` was consumed, when the input has unbalanced braces. If the group
    /// has no closing brace and a sync point follows, inserts the missing `}` before it so the
    /// group cannot swallow the following cells and rows. Otherwise the stream is left as it was.
    pub(crate) fn close_group_at_sync_point(&mut self) {
        let mut scan = self.scan_balanced(SyncPolicy::Normal);
        if scan.open == 0 {
            self.push_token(scan.end);
        } else if let Some(cut) = scan.cut {
            self.cut_at_sync_point(&mut scan.tokens, cut);
        }
        for t in scan.tokens.into_iter().rev() {
            self.push_token(t);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROBES: &[&str] = &[
        "}",
        "EOF",
        "&",
        "\\\\",
        "\\cr",
        "\\newline",
        "\\end",
        "\\right",
        "\\endgroup",
        "\\)",
        "\\]",
        "{",
        "\\begin",
        "\\left",
        "\\middle",
        "\\hline",
        "]",
        "a",
        "\\relax",
        "$",
    ];

    fn set(pred: fn(&str) -> bool) -> Vec<&'static str> {
        PROBES.iter().copied().filter(|t| pred(t)).collect()
    }

    #[test]
    fn predicates_keep_the_token_sets_they_replaced() {
        // Former `is_arg_boundary` (macro_expander.rs) and `is_def_boundary` (functions/def.rs).
        assert_eq!(
            set(ends_argument),
            [
                "}",
                "EOF",
                "&",
                "\\\\",
                "\\cr",
                "\\newline",
                "\\end",
                "\\right",
                "\\endgroup"
            ]
        );
        // Former `SyncTracker::observe` list.
        assert_eq!(
            set(is_sync_point),
            ["&", "\\\\", "\\cr", "\\newline", "\\end", "\\right"]
        );
        // Former `is_structural_boundary_func` (parser.rs), plus `\cr`, which is a macro and never
        // reaches the function lookup that guards this predicate.
        assert_eq!(
            set(stops_bare_function_arg),
            [
                "\\\\",
                "\\cr",
                "\\newline",
                "\\end",
                "\\right",
                "\\)",
                "\\]"
            ]
        );
        assert!(!crate::functions::FUNCTIONS.contains_key("\\cr"));
    }

    #[test]
    fn error_color_is_sanitised_once() {
        let opts = |c: &str| ParseOptions {
            throw_on_error: false,
            error_color: c.to_string(),
        };
        assert_eq!(Recovery::new(&opts(""), "").error_color(), "#cc0000");
        assert_eq!(Recovery::new(&opts("00ff00"), "").error_color(), "#00ff00");
        assert_eq!(Recovery::new(&opts(" blue "), "").error_color(), "blue");
        assert_eq!(Recovery::new(&opts("x;y"), "").error_color(), "#cc0000");
    }

    #[test]
    fn tolerate_returns_strict_and_hard_errors() {
        let strict = ParseOptions::default();
        let mut r = Recovery::new(&strict, "x");
        let err = r
            .tolerate(RecoveryKind::FallbackLiteral, ParseError::msg("bad"), None)
            .unwrap_err();
        assert_eq!(err.message, "bad");

        let tolerant = ParseOptions {
            throw_on_error: false,
            ..ParseOptions::default()
        };
        let mut r = Recovery::new(&tolerant, "x");
        assert!(r
            .tolerate(
                RecoveryKind::FallbackLiteral,
                ParseError::recursion_limit_exceeded(),
                None
            )
            .is_err());
        let loc = SourceLocation { start: 0, end: 1 };
        for _ in 0..2 {
            r.tolerate(
                RecoveryKind::FallbackLiteral,
                ParseError::at("bad", loc.clone()),
                None,
            )
            .unwrap();
        }
        let diags = r.take_diagnostics();
        assert_eq!(diags.len(), 1, "consecutive duplicates are dropped");
        assert_eq!(diags[0].span, 0..1);
    }

    #[test]
    fn parser_boundary_predicates_keep_their_token_sets() {
        // Former `END_OF_EXPRESSION` in `parser.rs`.
        assert_eq!(
            set(ends_expression),
            ["}", "&", "\\end", "\\right", "\\endgroup"]
        );
        // Former inline boundary list in `Parser::parse_delimiter_group`.
        assert_eq!(
            set(stops_delimiter_arg),
            [
                "}",
                "EOF",
                "&",
                "\\\\",
                "\\cr",
                "\\newline",
                "\\end",
                "\\right",
                "\\endgroup",
                "\\)",
                "\\]",
            ]
        );
    }

    #[test]
    fn env_boundary_predicates_keep_expected_sets() {
        // Former inline list in `parse_array`.
        assert_eq!(
            set(ends_array_body_tolerant),
            ["}", "EOF", "\\right", "\\endgroup"]
        );
        // Former inline list in `parse_prooftree`.
        assert_eq!(
            set(ends_prooftree_tolerant),
            ["}", "EOF", "&", "\\right", "\\endgroup"]
        );
        // Former inline lists in `handle_matrix` optional `[l|c|r]` alignment.
        assert_eq!(
            set(ends_matrix_align_opt),
            [
                "}",
                "EOF",
                "&",
                "\\\\",
                "\\cr",
                "\\newline",
                "\\end",
                "\\endgroup"
            ]
        );
    }
}
