use std::ops::Range;

use ratex_lexer::token::{SourceLocation, Token};

/// Configuration options for parsing LaTeX, modeled after KaTeX's `Settings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseOptions {
    /// If `true` (default), syntax or command errors return `Err(ParseError)`.
    /// If `false`, recoverable syntax and command errors produce colored inline AST nodes
    /// (`ParseNode::Color`) and record diagnostics instead of failing, while hard resource
    /// safety limits (`Recursion limit exceeded`, `Too many expansions`, allocation/layout
    /// budgets) still return `Err(ParseError)`.
    pub throw_on_error: bool,
    /// CSS hex or named color applied to recovered error nodes when `throw_on_error` is `false`
    /// (defaults to KaTeX's `"#cc0000"`).
    pub error_color: String,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self {
            throw_on_error: true,
            error_color: "#cc0000".to_string(),
        }
    }
}

/// Structured category of an automatic syntax/command recovery performed when `throw_on_error` is `false`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecoveryKind {
    UnclosedBrace,
    UnmatchedCloseBrace,
    MissingArgument,
    UnknownCommand,
    ModeIncompatible,
    InvalidScript,
    UnclosedLeftDelim,
    UnmatchedRightDelim,
    UnclosedEnvironment,
    TableStructure,
    MisplacedModifier,
    FallbackLiteral,
}

/// A diagnostic recorded during `throw_on_error: false` parsing, anchored to UTF-8 byte offsets
/// in the original `input` string passed to [`crate::parse_tolerant`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseDiagnostic {
    pub kind: RecoveryKind,
    pub message: String,
    pub span: Range<usize>,
}

/// Output of [`crate::parse_tolerant`]: the parsed/repaired AST together with recovery diagnostics.
#[derive(Debug, Clone)]
pub struct TolerantParseOutput {
    pub nodes: Vec<crate::parse_node::ParseNode>,
    pub diagnostics: Vec<ParseDiagnostic>,
}

/// Error type for the parser, modeled after KaTeX's ParseError.
#[derive(Debug, Clone)]
pub struct ParseError {
    pub message: String,
    pub loc: Option<SourceLocation>,
}

impl ParseError {
    pub fn new(message: impl Into<String>, token: Option<&Token>) -> Self {
        Self {
            message: message.into(),
            loc: token.map(|t| t.loc.clone()),
        }
    }

    pub fn msg(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            loc: None,
        }
    }

    pub fn at(message: impl Into<String>, loc: SourceLocation) -> Self {
        Self {
            message: message.into(),
            loc: Some(loc),
        }
    }

    pub fn recursion_limit_exceeded() -> Self {
        Self::msg("Recursion limit exceeded")
    }

    /// Returns `true` for hard stack/expansion/allocation/layout resource limit errors
    /// that must never be swallowed or recovered when `throw_on_error` is `false`.
    pub fn is_hard_resource_limit(&self) -> bool {
        let m = self.message.as_str();
        m.contains("Recursion limit exceeded")
            || m.contains("resource limit exceeded")
            || m.contains("Too many expansions")
    }
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(ref loc) = self.loc {
            write!(f, "ParseError at position {}: {}", loc.start, self.message)
        } else {
            write!(f, "ParseError: {}", self.message)
        }
    }
}

impl std::error::Error for ParseError {}

pub type ParseResult<T> = Result<T, ParseError>;
