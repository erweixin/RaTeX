use crate::expansion_budget::{Cost, ExpansionBudget};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
mod template;
use template::{token_cost, Template};

use ratex_lexer::token::{SourceLocation, Token};
use ratex_lexer::Lexer;

use crate::error::{ParseError, ParseResult, RecoveryKind};
use crate::functions::FUNCTIONS;
use crate::parse_node::Mode;
use crate::recovery::{ends_argument, Recovery, SyncPolicy};
use crate::stack_safety::{DepthBudget, MAX_INPUT_DEPTH};

/// Commands that act like macros but aren't defined as a macro, function, or symbol.
/// Used in `is_defined`.
pub static IMPLICIT_COMMANDS: &[&str] = &["^", "_", "\\limits", "\\nolimits"];

/// Handler type for function-based macros (e.g. \TextOrMath, \@ifstar).
/// Takes the MacroExpander mutably and returns tokens to push onto the stack.
pub type FnMacroHandler = fn(&mut MacroExpander) -> ParseResult<Vec<Token>>;

/// A macro definition: string template, token list, or function.
#[derive(Clone)]
pub enum MacroDefinition {
    /// Simple string expansion (e.g., `\def\foo{bar}` → "bar")
    Text(String),
    /// Pre-tokenized expansion with argument count
    Tokens { tokens: Vec<Token>, num_args: usize },
    /// Function-based macro (consumes tokens directly, returns expansion)
    Function(FnMacroHandler),
}

impl std::fmt::Debug for MacroDefinition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text(s) => write!(f, "Text({:?})", s),
            Self::Tokens { tokens, num_args } => {
                write!(f, "Tokens {{ {} tokens, {} args }}", tokens.len(), num_args)
            }
            Self::Function(_) => write!(f, "Function(...)"),
        }
    }
}

/// Immutable namespace storage. Aliases and group undo records share the body.
struct StoredMacro {
    definition: MacroDefinition,
    token_cost: Option<Cost>,
}
impl StoredMacro {
    fn new(definition: MacroDefinition) -> Self {
        let token_cost = match &definition {
            MacroDefinition::Tokens { tokens, .. } => token_cost(tokens),
            _ => Some(Cost::default()),
        };
        Self {
            definition,
            token_cost,
        }
    }
}

/// The MacroExpander (or "gullet") manages macro expansion.
///
/// It sits between the Lexer (mouth) and the Parser (stomach).
/// Tokens are read from the lexer, pushed onto an internal stack,
/// and macros are expanded until only non-expandable tokens remain.
///
/// Modeled after KaTeX's MacroExpander.ts.
pub struct MacroExpander<'a> {
    pub lexer: Lexer<'a>,
    pub mode: Mode,
    stack: Vec<Token>,
    macros: MacroNamespace,
    expansion_count: usize,
    allocation_budget: ExpansionBudget,
    max_expand: usize,
    depth_budget: DepthBudget,
    expand_tokens_depth: usize,
    /// Recovery policy and the diagnostic sink shared with the parser.
    pub(crate) recovery: Recovery<'a>,
}

// Builtins never change in place. Each parse stores only its own overrides;
// aliases and group undo records can safely retain these shared definitions.
static BUILTINS: LazyLock<HashMap<String, Arc<StoredMacro>>> = LazyLock::new(|| {
    let mut me = MacroExpander {
        lexer: Lexer::new(""),
        mode: Mode::Math,
        stack: Vec::new(),
        macros: MacroNamespace::empty(),
        expansion_count: 0,
        allocation_budget: ExpansionBudget::default(),
        max_expand: 1000,
        depth_budget: DepthBudget::new(MAX_INPUT_DEPTH),
        expand_tokens_depth: 0,
        recovery: Recovery::strict(""),
    };
    me.load_builtins();
    me.macros.current
});

/// Scoped macro namespace supporting group nesting.
struct MacroNamespace {
    builtins: Option<&'static HashMap<String, Arc<StoredMacro>>>,
    current: HashMap<String, Arc<StoredMacro>>,
    group_stack: Vec<HashMap<String, Option<Arc<StoredMacro>>>>,
}

impl MacroNamespace {
    fn new() -> Self {
        Self {
            builtins: Some(&BUILTINS),
            ..Self::empty()
        }
    }
    fn empty() -> Self {
        Self {
            builtins: None,
            current: HashMap::new(),
            group_stack: Vec::new(),
        }
    }

    fn get_shared(&self, name: &str) -> Option<&Arc<StoredMacro>> {
        self.current
            .get(name)
            .or_else(|| self.builtins.and_then(|b| b.get(name)))
    }
    fn get(&self, name: &str) -> Option<&MacroDefinition> {
        self.get_shared(name).map(|d| &d.definition)
    }

    fn set(&mut self, name: String, def: MacroDefinition) {
        self.set_shared(name, Arc::new(StoredMacro::new(def)));
    }
    fn set_shared(&mut self, name: String, def: Arc<StoredMacro>) {
        if let Some(undo) = self.group_stack.last_mut() {
            undo.entry(name.clone())
                .or_insert_with(|| self.current.get(&name).cloned());
        }
        self.current.insert(name, def);
    }

    fn set_global(&mut self, name: String, def: MacroDefinition) {
        self.current.insert(name, Arc::new(StoredMacro::new(def)));
    }

    fn has(&self, name: &str) -> bool {
        self.get_shared(name).is_some()
    }

    fn begin_group(&mut self) {
        self.group_stack.push(HashMap::new());
    }

    fn end_group(&mut self) {
        if let Some(undo) = self.group_stack.pop() {
            for (name, old_val) in undo {
                match old_val {
                    Some(def) => {
                        self.current.insert(name, def);
                    }
                    None => {
                        self.current.remove(&name);
                    }
                }
            }
        }
    }

    fn end_groups(&mut self) {
        while !self.group_stack.is_empty() {
            self.end_group();
        }
    }
}

/// Tokenize a macro expansion string into stack order (same as [`MacroDefinition::Text`] bodies).
fn lex_string_to_stack_tokens(text: &str, budget: &ExpansionBudget) -> ParseResult<Vec<Token>> {
    let mut lexer = Lexer::new(text);
    let mut tokens = Vec::new();
    loop {
        let span = lexer.next_span();
        if span.is_eof {
            break;
        }
        budget.charge(Some(Cost::token(span.text)), "generated text lexer")?;
        tokens.push(span.into_token());
    }
    tokens.reverse();
    Ok(tokens)
}

fn dotsc_space_after(next: &str) -> bool {
    matches!(
        next,
        ")" | "]"
            | "\\rbrack"
            | "\\}"
            | "\\rbrace"
            | "\\rangle"
            | "\\rceil"
            | "\\rfloor"
            | "\\rgroup"
            | "\\rmoustache"
            | "\\right"
            | "\\bigr"
            | "\\biggr"
            | "\\Bigr"
            | "\\Biggr"
            | "$"
            | ";"
            | "."
    )
}

fn dotso_space_after(next: &str) -> bool {
    next == "," || dotsc_space_after(next)
}

fn contextual_dots_for(next: &str) -> &'static str {
    if next == "," {
        "\\dotsc"
    } else if matches!(
        next,
        "\\not"
            | "+"
            | "="
            | "<"
            | ">"
            | "-"
            | "*"
            | ":"
            | "\\DOTSB"
            | "\\coprod"
            | "\\bigvee"
            | "\\bigwedge"
            | "\\biguplus"
            | "\\bigcap"
            | "\\bigcup"
            | "\\prod"
            | "\\sum"
            | "\\bigotimes"
            | "\\bigoplus"
            | "\\bigodot"
            | "\\bigsqcup"
            | "\\And"
            | "\\longrightarrow"
            | "\\Longrightarrow"
            | "\\longleftarrow"
            | "\\Longleftarrow"
            | "\\longleftrightarrow"
            | "\\Longleftrightarrow"
            | "\\mapsto"
            | "\\longmapsto"
            | "\\hookrightarrow"
            | "\\doteq"
            | "\\mathbin"
            | "\\mathrel"
            | "\\relbar"
            | "\\Relbar"
            | "\\xrightarrow"
            | "\\xleftarrow"
    ) || next.starts_with("\\not")
        || ratex_font::get_symbol(next, ratex_font::Mode::Math).is_some_and(|symbol| {
            matches!(
                symbol.group,
                ratex_font::symbols::Group::Bin | ratex_font::symbols::Group::Rel
            )
        })
    {
        "\\dotsb"
    } else if matches!(
        next,
        "\\DOTSI" | "\\int" | "\\oint" | "\\iint" | "\\iiint" | "\\iiiint" | "\\idotsint"
    ) {
        "\\dotsi"
    } else if next == "\\DOTSX" {
        "\\dotsx"
    } else {
        "\\dotso"
    }
}

impl<'a> MacroExpander<'a> {
    pub fn new(input: &'a str, mode: Mode) -> Self {
        Self::new_with_budget(input, mode, DepthBudget::new(MAX_INPUT_DEPTH))
    }

    pub(crate) fn new_with_budget(input: &'a str, mode: Mode, depth_budget: DepthBudget) -> Self {
        Self {
            lexer: Lexer::new(input),
            mode,
            stack: Vec::new(),
            macros: MacroNamespace::new(),
            expansion_count: 0,
            allocation_budget: ExpansionBudget::default(),
            max_expand: 1000,
            depth_budget,
            expand_tokens_depth: 0,
            recovery: Recovery::strict(input),
        }
    }

    pub(crate) fn stack_len(&self) -> usize {
        self.stack.len()
    }

    pub(crate) fn truncate_stack(&mut self, len: usize) {
        self.stack.truncate(len);
    }

    #[cfg(feature = "mhchem")]
    fn error_literal_tokens(
        &mut self,
        raw_text: &str,
        loc: SourceLocation,
    ) -> ParseResult<Vec<Token>> {
        if self.depth_budget.remaining() < 2 {
            let ch = raw_text.chars().next().unwrap_or('?');
            let s = ch.to_string();
            self.allocation_budget
                .charge(Some(Cost::token(&s)), "error literal fallback")?;
            return Ok(vec![Token {
                text: s,
                loc,
                noexpand: false,
                treat_as_relax: false,
            }]);
        }

        let error_color = self.recovery.error_color().to_string();
        let mut forward: Vec<Token> = Vec::new();
        let mut push_tok = |text: &str| -> ParseResult<()> {
            self.allocation_budget
                .charge(Some(Cost::token(text)), "error literal token")?;
            forward.push(Token {
                text: text.to_string(),
                loc: loc.clone(),
                noexpand: false,
                treat_as_relax: false,
            });
            Ok(())
        };

        push_tok("\\textcolor")?;
        push_tok("{")?;
        push_tok(&error_color)?;
        push_tok("}")?;
        push_tok("{")?;
        push_tok("\\text")?;
        push_tok("{")?;
        for ch in raw_text.chars() {
            let escaped = match ch {
                '\\' => "\\textbackslash",
                '{' => "\\{",
                '}' => "\\}",
                '$' => "\\$",
                '&' => "\\&",
                '#' => "\\#",
                '%' => "\\%",
                '_' => "\\_",
                '^' => "\\textasciicircum",
                '~' => "\\textasciitilde",
                ' ' | '\n' | '\r' | '\t' => "\\ ",
                _ => {
                    let mut buf = [0u8; 4];
                    let s = ch.encode_utf8(&mut buf);
                    push_tok(s)?;
                    continue;
                }
            };
            push_tok(escaped)?;
        }
        push_tok("}")?;
        push_tok("}")?;
        forward.reverse();
        Ok(forward)
    }

    fn load_builtins(&mut self) {
        let builtins: &[(&str, &str)] = &[
            // ── Grouping ──
            ("\\bgroup", "{"),
            ("\\egroup", "}"),

            // ── Symbols from latex.ltx ──
            ("\\lq", "`"),
            ("\\rq", "'"),
            // \lbrack and \rbrack are in the symbol table directly
            ("\\aa", "\\r a"),
            ("\\AA", "\\r A"),

            // ── Active characters ──
            ("~", "\\nobreakspace"),

            // ── Phantoms ──
            ("\\hphantom", "\\smash{\\phantom{#1}}"),

            // ── Negated symbols ──
            ("\\not", "\\html@mathml{\\mathrel{\\mathrlap\\@not}\\nobreak}{\\char\"338}"),
            ("\\neq", "\\html@mathml{\\mathrel{\\not=}}{\\mathrel{\\char`≠}}"),
            ("\\ne", "\\neq"),
            ("\u{2260}", "\\neq"),
            ("\\notin", "\\html@mathml{\\mathrel{{\\in}\\mathllap{/\\mskip1mu}}}{\\mathrel{\\char`∉}}"),
            ("\u{2209}", "\\notin"),
            ("\\notni", "\\html@mathml{\\not\\ni}{\\mathrel{\\char`\u{220C}}}"),
            ("\u{220C}", "\\notni"),
            // \le and \ge are in the symbol table directly, not macros

            // ── amsmath iff/implies ──
            ("\\iff", "\\DOTSB\\;\\Longleftrightarrow\\;"),
            ("\\implies", "\\DOTSB\\;\\Longrightarrow\\;"),
            ("\\impliedby", "\\DOTSB\\;\\Longleftarrow\\;"),

            // ── Italic Greek capitals ──
            ("\\varGamma", "\\mathit{\\Gamma}"),
            ("\\varDelta", "\\mathit{\\Delta}"),
            ("\\varTheta", "\\mathit{\\Theta}"),
            ("\\varLambda", "\\mathit{\\Lambda}"),
            ("\\varXi", "\\mathit{\\Xi}"),
            ("\\varPi", "\\mathit{\\Pi}"),
            ("\\varSigma", "\\mathit{\\Sigma}"),
            ("\\varUpsilon", "\\mathit{\\Upsilon}"),
            ("\\varPhi", "\\mathit{\\Phi}"),
            ("\\varPsi", "\\mathit{\\Psi}"),
            ("\\varOmega", "\\mathit{\\Omega}"),

            // ── Spacing (mode-aware via \TextOrMath) ──
            ("\\,", "\\TextOrMath{\\kern{.1667em}}{\\mskip{3mu}}"),
            ("\\thinspace", "\\,"),
            ("\\>", "\\mskip{4mu}"),
            ("\\:", "\\TextOrMath{\\kern{.2222em}}{\\mskip{4mu}}"),
            ("\\medspace", "\\:"),
            ("\\;", "\\TextOrMath{\\kern{.2777em}}{\\mskip{5mu}}"),
            ("\\thickspace", "\\;"),
            ("\\!", "\\TextOrMath{\\kern{-.1667em}}{\\mskip{-3mu}}"),
            ("\\negthinspace", "\\!"),
            ("\\negmedspace", "\\TextOrMath{\\kern{-.2222em}}{\\mskip{-4mu}}"),
            ("\\negthickspace", "\\TextOrMath{\\kern{-.2777em}}{\\mskip{-5mu}}"),
            ("\\enspace", "\\kern.5em "),
            ("\\enskip", "\\hskip.5em\\relax"),
            ("\\quad", "\\hskip1em\\relax"),
            ("\\qquad", "\\hskip2em\\relax"),

            // ── Newline ──
            ("\\newline", "\\\\\\relax"),

            // ── hspace ──
            ("\\@hspace", "\\hskip #1\\relax"),
            ("\\@hspacer", "\\rule{0pt}{0pt}\\hskip #1\\relax"),

            // ── llap / rlap / clap ──
            ("\\llap", "\\mathllap{\\textrm{#1}}"),
            ("\\rlap", "\\mathrlap{\\textrm{#1}}"),
            ("\\clap", "\\mathclap{\\textrm{#1}}"),

            // ── Logos ──
            ("\\TeX", "\\textrm{\\html@mathml{T\\kern-.1667em\\raisebox{-.5ex}{E}\\kern-.125emX}{TeX}}"),
            ("\\LaTeX", "\\textrm{\\html@mathml{L\\kern-.36em\\raisebox{0.21em}{\\scriptstyle A}\\kern-.15em\\TeX}{LaTeX}}"),
            ("\\KaTeX", "\\textrm{\\html@mathml{K\\kern-.17em\\raisebox{0.21em}{\\scriptstyle A}\\kern-.15em\\TeX}{KaTeX}}"),

            // ── imath / jmath ──
            ("\\imath", "\\html@mathml{\\@imath}{\u{0131}}"),
            ("\\jmath", "\\html@mathml{\\@jmath}{\u{0237}}"),

            // ── minuso ──
            ("\\minuso", "\\mathbin{\\html@mathml{{\\mathrlap{\\mathchoice{\\kern{0.145em}}{\\kern{0.145em}}{\\kern{0.1015em}}{\\kern{0.0725em}}\\circ}{-}}}{\\char`\u{29B5}}}"),
            ("\\clap", "\\mathclap{\\textrm{#1}}"),

            // ── mathstrut / underbar ──
            ("\\mathstrut", "\\vphantom{(}"),
            ("\\underbar", "\\underline{\\text{#1}}"),

            // ── Bbbk ──
            ("\\Bbbk", "\\Bbb{k}"),

            // ── substack ──
            ("\\substack", "\\begin{subarray}{c}#1\\end{subarray}"),

            // ── boxed ──
            ("\\boxed", "\\fbox{$\\displaystyle{#1}$}"),

            // ── colon ──
            ("\\colon", "\\nobreak\\mskip2mu\\mathpunct{}\\mathchoice{\\mkern-3mu}{\\mkern-3mu}{}{}{:}\\mskip6mu\\relax"),

            // ── dots ──
            ("\\cdots", "\\@cdots"),
            ("\\dotsb", "\\cdots"),
            ("\\dotsm", "\\cdots"),
            ("\\dotsi", "\\!\\cdots"),
            ("\\dotsx", "\\ldots\\,"),
            ("\\DOTSI", "\\relax"),
            ("\\DOTSB", "\\relax"),
            ("\\DOTSX", "\\relax"),

            // ── negated relations / corners (→ symbol table \@xxx) ──
            ("\\gvertneqq", "\\@gvertneqq"),
            ("\\lvertneqq", "\\@lvertneqq"),
            ("\\ngeqq", "\\@ngeqq"),
            ("\\ngeqslant", "\\@ngeqslant"),
            ("\\nleqq", "\\@nleqq"),
            ("\\nleqslant", "\\@nleqslant"),
            ("\\nshortmid", "\\@nshortmid"),
            ("\\nshortparallel", "\\@nshortparallel"),
            ("\\nsubseteqq", "\\@nsubseteqq"),
            ("\\nsupseteqq", "\\@nsupseteqq"),
            ("\\ulcorner", "\\@ulcorner"),
            ("\\urcorner", "\\@urcorner"),
            ("\\llcorner", "\\@llcorner"),
            ("\\lrcorner", "\\@lrcorner"),
            ("\\varsubsetneq", "\\@varsubsetneq"),
            ("\\varsubsetneqq", "\\@varsubsetneqq"),
            ("\\varsupsetneq", "\\@varsupsetneq"),
            ("\\varsupsetneqq", "\\@varsupsetneqq"),

            // ── delimiters / text (compose from existing) ──
            // Match KaTeX `macros.ts` html@mathml first branch (STIX-style white tortoise brackets).
            ("\\lBrace", "\\mathopen{\\{\\mkern-3.2mu[}"),
            ("\\rBrace", "\\mathclose{]\\mkern-3.2mu\\}}"),
            ("\\llbracket", "\\mathopen{[\\mkern-3.2mu[}"),
            ("\\rrbracket", "\\mathclose{]\\mkern-3.2mu]}"),
            ("\\copyright", "\\textcircled{c}"),
            ("\\textregistered", "\\textcircled{\\scriptsize R}"),
            ("\\textcopyright", "\\html@mathml{\\textcircled{c}}{\\char`©}"),

            // ── tmspace (TeX primitive used by \, \: \; \!) ──
            // KaTeX `\tmspace` takes 3 args: sign (+/-), mu-glue, em-kern.
            ("\\tmspace", "\\TextOrMath{\\kern#1#3}{\\mskip#1#2}\\relax"),

            // ── Unicode shorthand aliases ──
            // Mirrors the `defineMacro("\u{...}", "...")` block in
            // KaTeX `src/macros.ts`, so users can paste raw glyphs and
            // get the same expansion as the named macro.
            // Stacked relations (\u2258..\u225F).
            ("\u{2258}", "\\mathrel{\u{E258}}"),
            ("\u{2259}", "\\stackrel{\\tiny\\wedge}{=}"),
            ("\u{225A}", "\\stackrel{\\tiny\\vee}{=}"),
            ("\u{225B}", "\\stackrel{\\scriptsize\\star}{=}"),
            ("\u{225D}", "\\stackrel{\\tiny\\mathrm{def}}{=}"),
            ("\u{225E}", "\\mathrel{\u{E25E}}"),
            ("\u{225F}", "\\stackrel{\\tiny?}{=}"),
            // Misc relations / corners / punctuation.
            ("\u{27C2}", "\\perp"),
            ("\u{203C}", "\\mathclose{!\\mkern-0.8mu!}"),
            ("\u{231C}", "\\ulcorner"),
            ("\u{231D}", "\\urcorner"),
            ("\u{231E}", "\\llcorner"),
            ("\u{231F}", "\\lrcorner"),
            ("\u{00A9}", "\\copyright"),
            ("\u{00AE}", "\\textregistered"),
            // Mathtools colon variants (∷ ∹ ≔ ≕ ⩴).
            ("\u{2237}", "\\dblcolon"),
            ("\u{2239}", "\\eqcolon"),
            ("\u{2254}", "\\coloneqq"),
            ("\u{2255}", "\\eqqcolon"),
            ("\u{2A74}", "\\Coloneqq"),
            // stmaryrd brackets.
            ("\u{27E6}", "\\llbracket"),
            ("\u{27E7}", "\\rrbracket"),
            ("\u{2983}", "\\lBrace"),
            ("\u{2984}", "\\rBrace"),
            // Plimsoll.
            ("\u{29B5}", "\\minuso"),

            // ── vdots ──
            ("\\vdots", "{\\varvdots\\rule{0pt}{15pt}}"),
            ("\u{22ee}", "\\vdots"),

            // ── bmod / pod / pmod / mod ──
            ("\\bmod", "\\mathchoice{\\mskip1mu}{\\mskip1mu}{\\mskip5mu}{\\mskip5mu}\\mathbin{\\rm mod}\\mathchoice{\\mskip1mu}{\\mskip1mu}{\\mskip5mu}{\\mskip5mu}"),
            ("\\pod", "\\allowbreak\\mathchoice{\\mkern18mu}{\\mkern8mu}{\\mkern8mu}{\\mkern8mu}(#1)"),
            ("\\pmod", "\\pod{{\\rm mod}\\mkern6mu#1}"),
            ("\\mod", "\\allowbreak\\mathchoice{\\mkern18mu}{\\mkern12mu}{\\mkern12mu}{\\mkern12mu}{\\rm mod}\\,\\,#1"),

            // ── limsup / liminf / etc ──
            ("\\limsup", "\\DOTSB\\operatorname*{lim\\,sup}"),
            ("\\liminf", "\\DOTSB\\operatorname*{lim\\,inf}"),
            ("\\injlim", "\\DOTSB\\operatorname*{inj\\,lim}"),
            ("\\projlim", "\\DOTSB\\operatorname*{proj\\,lim}"),
            ("\\varlimsup", "\\DOTSB\\operatorname*{\\overline{\\mathrm{lim}}}"),
            ("\\varliminf", "\\DOTSB\\operatorname*{\\underline{\\mathrm{lim}}}"),
            ("\\varinjlim", "\\DOTSB\\operatorname*{\\underrightarrow{\\mathrm{lim}}}"),
            ("\\varprojlim", "\\DOTSB\\operatorname*{\\underleftarrow{\\mathrm{lim}}}"),

            // ── statmath ──
            ("\\argmin", "\\DOTSB\\operatorname*{arg\\,min}"),
            ("\\argmax", "\\DOTSB\\operatorname*{arg\\,max}"),
            ("\\plim", "\\DOTSB\\mathop{\\operatorname{plim}}\\limits"),

            // ── mathtools colon variants ──
            ("\\ordinarycolon", ":"),
            ("\\vcentcolon", "\\mathrel{\\mathop\\ordinarycolon}"),
            ("\\dblcolon", "\\html@mathml{\\mathrel{\\vcentcolon\\mathrel{\\mkern-.9mu}\\vcentcolon}}{\\mathop{\\char\"2237}}"),
            ("\\coloneqq", "\\html@mathml{\\mathrel{\\vcentcolon\\mathrel{\\mkern-1.2mu}=}}{\\mathop{\\char\"2254}}"),
            ("\\Coloneqq", "\\html@mathml{\\mathrel{\\dblcolon\\mathrel{\\mkern-1.2mu}=}}{\\mathop{\\char\"2237\\char\"3d}}"),
            ("\\coloneq", "\\html@mathml{\\mathrel{\\vcentcolon\\mathrel{\\mkern-1.2mu}\\mathrel{-}}}{\\mathop{\\char\"3a\\char\"2212}}"),
            ("\\Coloneq", "\\html@mathml{\\mathrel{\\dblcolon\\mathrel{\\mkern-1.2mu}\\mathrel{-}}}{\\mathop{\\char\"2237\\char\"2212}}"),
            ("\\eqqcolon", "\\html@mathml{\\mathrel{=\\mathrel{\\mkern-1.2mu}\\vcentcolon}}{\\mathop{\\char\"2255}}"),
            ("\\Eqqcolon", "\\html@mathml{\\mathrel{=\\mathrel{\\mkern-1.2mu}\\dblcolon}}{\\mathop{\\char\"3d\\char\"2237}}"),
            ("\\eqcolon", "\\html@mathml{\\mathrel{\\mathrel{-}\\mathrel{\\mkern-1.2mu}\\vcentcolon}}{\\mathop{\\char\"2239}}"),
            ("\\Eqcolon", "\\html@mathml{\\mathrel{\\mathrel{-}\\mathrel{\\mkern-1.2mu}\\dblcolon}}{\\mathop{\\char\"2212\\char\"2237}}"),
            ("\\colonapprox", "\\html@mathml{\\mathrel{\\vcentcolon\\mathrel{\\mkern-1.2mu}\\approx}}{\\mathop{\\char\"3a\\char\"2248}}"),
            ("\\Colonapprox", "\\html@mathml{\\mathrel{\\dblcolon\\mathrel{\\mkern-1.2mu}\\approx}}{\\mathop{\\char\"2237\\char\"2248}}"),
            ("\\colonsim", "\\html@mathml{\\mathrel{\\vcentcolon\\mathrel{\\mkern-1.2mu}\\sim}}{\\mathop{\\char\"3a\\char\"223c}}"),
            ("\\Colonsim", "\\html@mathml{\\mathrel{\\dblcolon\\mathrel{\\mkern-1.2mu}\\sim}}{\\mathop{\\char\"2237\\char\"223c}}"),

            // ── colonequals alternate names ──
            ("\\ratio", "\\vcentcolon"),
            ("\\coloncolon", "\\dblcolon"),
            ("\\colonequals", "\\coloneqq"),
            ("\\coloncolonequals", "\\Coloneqq"),
            ("\\equalscolon", "\\eqqcolon"),
            ("\\equalscoloncolon", "\\Eqqcolon"),
            ("\\colonminus", "\\coloneq"),
            ("\\coloncolonminus", "\\Coloneq"),
            ("\\minuscolon", "\\eqcolon"),
            ("\\minuscoloncolon", "\\Eqcolon"),
            ("\\coloncolonapprox", "\\Colonapprox"),
            ("\\coloncolonsim", "\\Colonsim"),
            ("\\simcolon", "\\mathrel{\\sim\\mathrel{\\mkern-1.2mu}\\vcentcolon}"),
            ("\\simcoloncolon", "\\mathrel{\\sim\\mathrel{\\mkern-1.2mu}\\dblcolon}"),
            ("\\approxcolon", "\\mathrel{\\approx\\mathrel{\\mkern-1.2mu}\\vcentcolon}"),
            ("\\approxcoloncolon", "\\mathrel{\\approx\\mathrel{\\mkern-1.2mu}\\dblcolon}"),

            // ── braket (string-based) ──
            ("\\bra", "\\mathinner{\\langle{#1}|}"),
            ("\\ket", "\\mathinner{|{#1}\\rangle}"),
            ("\\braket", "\\mathinner{\\langle{#1}\\rangle}"),
            ("\\Braket", "\\bra@ket{\\left\\langle}{\\,\\middle\\vert\\,}{\\,\\middle\\vert\\,}{\\right\\rangle}"),
            ("\\Bra", "\\left\\langle#1\\right|"),
            ("\\Ket", "\\left|#1\\right\\rangle"),

            // ── texvc (MediaWiki) ──
            ("\\darr", "\\downarrow"),
            ("\\dArr", "\\Downarrow"),
            ("\\Darr", "\\Downarrow"),
            ("\\lang", "\\langle"),
            ("\\rang", "\\rangle"),
            ("\\uarr", "\\uparrow"),
            ("\\uArr", "\\Uparrow"),
            ("\\Uarr", "\\Uparrow"),
            ("\\N", "\\mathbb{N}"),
            ("\\R", "\\mathbb{R}"),
            ("\\Z", "\\mathbb{Z}"),
            ("\\alef", "\\aleph"),
            ("\\alefsym", "\\aleph"),
            ("\\Alpha", "\\mathrm{A}"),
            ("\\Beta", "\\mathrm{B}"),
            ("\\bull", "\\bullet"),
            ("\\Chi", "\\mathrm{X}"),
            ("\\clubs", "\\clubsuit"),
            ("\\cnums", "\\mathbb{C}"),
            ("\\Complex", "\\mathbb{C}"),
            ("\\Dagger", "\\ddagger"),
            ("\\diamonds", "\\diamondsuit"),
            ("\\empty", "\\emptyset"),
            ("\\Epsilon", "\\mathrm{E}"),
            ("\\Eta", "\\mathrm{H}"),
            ("\\exist", "\\exists"),
            ("\\harr", "\\leftrightarrow"),
            ("\\hArr", "\\Leftrightarrow"),
            ("\\Harr", "\\Leftrightarrow"),
            ("\\hearts", "\\heartsuit"),
            ("\\image", "\\Im"),
            ("\\infin", "\\infty"),
            ("\\Iota", "\\mathrm{I}"),
            ("\\isin", "\\in"),
            ("\\Kappa", "\\mathrm{K}"),
            ("\\larr", "\\leftarrow"),
            ("\\lArr", "\\Leftarrow"),
            ("\\Larr", "\\Leftarrow"),
            ("\\lrarr", "\\leftrightarrow"),
            ("\\lrArr", "\\Leftrightarrow"),
            ("\\Lrarr", "\\Leftrightarrow"),
            ("\\Mu", "\\mathrm{M}"),
            ("\\natnums", "\\mathbb{N}"),
            ("\\Nu", "\\mathrm{N}"),
            ("\\Omicron", "\\mathrm{O}"),
            ("\\plusmn", "\\pm"),
            ("\\rarr", "\\rightarrow"),
            ("\\rArr", "\\Rightarrow"),
            ("\\Rarr", "\\Rightarrow"),
            ("\\real", "\\Re"),
            ("\\reals", "\\mathbb{R}"),
            ("\\Reals", "\\mathbb{R}"),
            ("\\Rho", "\\mathrm{P}"),
            ("\\sdot", "\\cdot"),
            ("\\sect", "\\S"),
            ("\\spades", "\\spadesuit"),
            ("\\sub", "\\subset"),
            ("\\sube", "\\subseteq"),
            ("\\supe", "\\supseteq"),
            ("\\Tau", "\\mathrm{T}"),
            ("\\thetasym", "\\vartheta"),
            ("\\weierp", "\\wp"),
            ("\\Zeta", "\\mathrm{Z}"),

            // ── Khan Academy color aliases ──
            ("\\blue", "\\textcolor{##6495ed}{#1}"),
            ("\\orange", "\\textcolor{##ffa500}{#1}"),
            ("\\pink", "\\textcolor{##ff00af}{#1}"),
            ("\\red", "\\textcolor{##df0030}{#1}"),
            ("\\green", "\\textcolor{##28ae7b}{#1}"),
            ("\\gray", "\\textcolor{gray}{#1}"),
            ("\\purple", "\\textcolor{##9d38bd}{#1}"),

            // ── Unicode script letters ──
            ("\u{212C}", "\\mathscr{B}"),
            ("\u{2130}", "\\mathscr{E}"),
            ("\u{2131}", "\\mathscr{F}"),
            ("\u{210B}", "\\mathscr{H}"),
            ("\u{2110}", "\\mathscr{I}"),
            ("\u{2112}", "\\mathscr{L}"),
            ("\u{2133}", "\\mathscr{M}"),
            ("\u{211B}", "\\mathscr{R}"),
            ("\u{212D}", "\\mathfrak{C}"),
            ("\u{210C}", "\\mathfrak{H}"),
            ("\u{2128}", "\\mathfrak{Z}"),

            // ── notni ──
            ("\\notni", "\\html@mathml{\\not\\ni}{\\mathrel{\\char`\u{220C}}}"),

            // ── actuarialangle ──
            ("\\angln", "{\\angl n}"),

            // ── set/Set (braket notation, simplified) ──
            ("\\set", "\\bra@set{\\{\\,}{\\mid}{}{\\,\\}}"),
            ("\\Set", "\\bra@set{\\left\\{\\:}{\\;\\middle\\vert\\;}{\\;\\middle\\Vert\\;}{\\:\\right\\}}"),
        ];

        for &(name, expansion) in builtins {
            self.macros.set(
                name.to_string(),
                MacroDefinition::Text(expansion.to_string()),
            );
        }

        self.load_function_macros();
        #[cfg(feature = "mhchem")]
        self.load_mhchem_macros();
    }

    fn load_function_macros(&mut self) {
        // \noexpand: mark the next token as non-expandable (only if expandable)
        self.macros.set(
            "\\noexpand".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                let mut tok = me.pop_token();
                if me.is_expandable(&tok.text) {
                    tok.noexpand = true;
                    tok.treat_as_relax = true;
                }
                Ok(vec![tok])
            }),
        );

        // \@firstoftwo{A}{B} → A
        // NOTE: consume_args returns tokens in stack order (reversed).
        // We return them as-is since expand_once does stack.extend(tokens).
        self.macros.set(
            "\\@firstoftwo".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                let args = me.consume_args(2)?;
                Ok(args.into_iter().next().unwrap())
            }),
        );

        // \@secondoftwo{A}{B} → B
        self.macros.set(
            "\\@secondoftwo".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                let args = me.consume_args(2)?;
                Ok(args.into_iter().nth(1).unwrap())
            }),
        );

        // \@ifnextchar{C}{T}{F}: peek; if next non-space == C then T else F
        self.macros.set(
            "\\@ifnextchar".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                let args = me.consume_args(3)?;
                me.consume_spaces();
                let next = me.future().text.clone();
                let char_arg = &args[0];
                // char_arg is reversed; the "first" char in original order is the last element
                let char_text = char_arg.first().map_or("", |t| t.text.as_str());
                if next == char_text {
                    Ok(args.into_iter().nth(1).unwrap())
                } else {
                    Ok(args.into_iter().nth(2).unwrap())
                }
            }),
        );

        // \@ifstar{with-star}{without-star}: if next is * → consume * and use first arg
        self.macros.set(
            "\\@ifstar".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                let args = me.consume_args(2)?;
                let next = me.future().text.clone();
                if next == "*" {
                    me.pop_token();
                    Ok(args.into_iter().nth(0).unwrap())
                } else {
                    Ok(args.into_iter().nth(1).unwrap())
                }
            }),
        );

        // \TextOrMath{text-branch}{math-branch}: choose based on mode
        self.macros.set(
            "\\TextOrMath".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                let args = me.consume_args(2)?;
                if me.mode == Mode::Text {
                    Ok(args.into_iter().nth(0).unwrap())
                } else {
                    Ok(args.into_iter().nth(1).unwrap())
                }
            }),
        );

        // AMSMath's contextual \dots selection. It expands the following token
        // once before classifying it, matching KaTeX's expandAfterFuture().
        self.macros.set(
            "\\dots".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                let _guard = me
                    .depth_budget
                    .enter()
                    .map_err(|_| ParseError::recursion_limit_exceeded())?;
                me.expand_once(false)?;
                let next = me.future().text.clone();
                lex_string_to_stack_tokens(contextual_dots_for(&next), &me.allocation_budget)
            }),
        );

        // \dotso and \cdots add a thin space before punctuation/right
        // delimiters. \dotsc intentionally excludes a following comma.
        self.macros.set(
            "\\dotso".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                let next = me.future().text.clone();
                let text = if dotso_space_after(&next) {
                    "\\ldots\\,"
                } else {
                    "\\ldots"
                };
                lex_string_to_stack_tokens(text, &me.allocation_budget)
            }),
        );

        self.macros.set(
            "\\dotsc".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                let next = me.future().text.clone();
                let text = if dotsc_space_after(&next) {
                    "\\ldots\\,"
                } else {
                    "\\ldots"
                };
                lex_string_to_stack_tokens(text, &me.allocation_budget)
            }),
        );

        self.macros.set(
            "\\cdots".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                let next = me.future().text.clone();
                let text = if dotso_space_after(&next) {
                    "\\@cdots\\,"
                } else {
                    "\\@cdots"
                };
                lex_string_to_stack_tokens(text, &me.allocation_budget)
            }),
        );

        // \html@mathml is registered as a function in htmlmathml.rs

        // \newcommand{\name}[nargs]{body}
        self.macros.set(
            "\\newcommand".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                handle_newcommand(me, false, true)
            }),
        );

        // \renewcommand{\name}[nargs]{body}
        self.macros.set(
            "\\renewcommand".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                handle_newcommand(me, true, false)
            }),
        );

        // \providecommand{\name}[nargs]{body}
        self.macros.set(
            "\\providecommand".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                handle_newcommand(me, true, true)
            }),
        );

        // \char: parse decimal/octal/hex/backtick number → \@char{N}
        self.macros.set(
            "\\char".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                let mut tok = me.pop_token();
                let base: u32 = if tok.text == "'" {
                    tok = me.pop_token();
                    8
                } else if tok.text == "\"" {
                    tok = me.pop_token();
                    16
                } else if tok.text == "`" {
                    tok = me.pop_token();
                    if me.is_tolerant() && ends_argument(&tok.text) {
                        let loc = tok.loc.clone();
                        me.push_token(tok);
                        me.record_diagnostic(
                            RecoveryKind::MissingArgument,
                            "Expected character after \\char`",
                            &loc,
                        );
                        return me.invalid_char_tokens(&loc);
                    }
                    let number = if tok.text.starts_with('\\') {
                        tok.text.chars().nth(1).map_or(0, |c| c as i64)
                    } else {
                        tok.text.chars().next().map_or(0, |c| c as i64)
                    };
                    return me.char_tokens(number, &tok.loc);
                } else {
                    10
                };

                if me.is_tolerant() && ends_argument(&tok.text) {
                    let loc = tok.loc.clone();
                    me.push_token(tok);
                    me.record_diagnostic(
                        RecoveryKind::MissingArgument,
                        "Missing number after \\char",
                        &loc,
                    );
                    return me.invalid_char_tokens(&loc);
                }

                let mut number = match i64::from_str_radix(&tok.text, base) {
                    Ok(n) => n,
                    Err(_) if me.is_tolerant() => {
                        me.record_diagnostic(
                            RecoveryKind::MissingArgument,
                            format!("Invalid number '{}' for \\char", tok.text),
                            &tok.loc,
                        );
                        return me.invalid_char_tokens(&tok.loc);
                    }
                    Err(_) => 0,
                };
                loop {
                    let next = me.future().text.clone();
                    if let Ok(d) = i64::from_str_radix(&next, base) {
                        me.pop_token();
                        match number
                            .checked_mul(i64::from(base))
                            .and_then(|n| n.checked_add(d))
                        {
                            Some(n) => number = n,
                            None => {
                                me.tolerate(
                                    RecoveryKind::MissingArgument,
                                    ParseError::msg("\\char number out of range"),
                                    Some(&tok.loc),
                                )?;
                                return me.invalid_char_tokens(&tok.loc);
                            }
                        }
                    } else {
                        break;
                    }
                }

                me.char_tokens(number, &tok.loc)
            }),
        );

        // \operatorname: \@ifstar\operatornamewithlimits\operatorname@
        self.macros.set(
            "\\operatorname".to_string(),
            MacroDefinition::Text("\\@ifstar\\operatornamewithlimits\\operatorname@".to_string()),
        );

        // \message{...}: consume argument and discard (no-op)
        self.macros.set(
            "\\message".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                let _args = me.consume_args(1)?;
                Ok(vec![])
            }),
        );

        // \errmessage{...}: consume argument and discard (no-op)
        self.macros.set(
            "\\errmessage".to_string(),
            MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                let _args = me.consume_args(1)?;
                Ok(vec![])
            }),
        );

        // KaTeX HTML extensions: no-op (only render content, no HTML attributes).
        // Not standard LaTeX; for compatibility we parse and expand to second argument only.
        // \htmlStyle is registered as a real function so the renderer can honor basic CSS.
        for name in &["\\htmlClass", "\\htmlData", "\\htmlId"] {
            let name = (*name).to_string();
            self.macros.set(
                name.clone(),
                MacroDefinition::Function(|me: &mut MacroExpander| -> ParseResult<Vec<Token>> {
                    let args = me.consume_args(2)?;
                    let content = args
                        .into_iter()
                        .nth(1)
                        .unwrap()
                        .into_iter()
                        .rev()
                        .collect::<Vec<_>>();
                    Ok(content)
                }),
            );
        }

        self.macros.set(
            "\\bra@ket".to_string(),
            MacroDefinition::Function(|me| me.expand_braket(false)),
        );
        self.macros.set(
            "\\bra@set".to_string(),
            MacroDefinition::Function(|me| me.expand_braket(true)),
        );
    }

    /// mhchem extension macros (`\ce`, `\pu`, `\tripledash`), as registered by
    /// KaTeX's `contrib/mhchem`. Without the `mhchem` feature they are undefined.
    #[cfg(feature = "mhchem")]
    fn load_mhchem_macros(&mut self) {
        // \\tripledash: used by the `\\bond{~...}` forms
        self.macros.set(
            "\\tripledash".to_string(),
            MacroDefinition::Text(
                "{\\vphantom{-}\\raisebox{2.56mu}{$\\mkern2mu\\tiny\\text{-}\\mkern1mu\\text{-}\\mkern1mu\\text{-}\\mkern2mu$}}"
                    .to_string(),
            ),
        );

        // \\ce / \\pu: KaTeX mhchem 3.3.0 (Rust port in `crate::mhchem`)
        self.macros.set(
            "\\ce".to_string(),
            MacroDefinition::Function(|me| me.expand_mhchem("\\ce", "ce")),
        );
        self.macros.set(
            "\\pu".to_string(),
            MacroDefinition::Function(|me| me.expand_mhchem("\\pu", "pu")),
        );
    }

    fn char_tokens(&self, number: i64, loc: &SourceLocation) -> ParseResult<Vec<Token>> {
        let text = self
            .allocation_budget
            .format(format_args!("\\@char{{{number}}}"))?;
        let mut tokens = lex_string_to_stack_tokens(&text, &self.allocation_budget)?;
        for t in &mut tokens {
            t.loc = loc.clone();
        }
        Ok(tokens)
    }

    fn invalid_char_tokens(&self, loc: &SourceLocation) -> ParseResult<Vec<Token>> {
        let mut tokens = lex_string_to_stack_tokens("\\@char{invalid}", &self.allocation_budget)?;
        for t in &mut tokens {
            t.loc = loc.clone();
        }
        Ok(tokens)
    }

    #[cfg(feature = "mhchem")]
    fn expand_mhchem(&mut self, cmd: &str, mode: &str) -> ParseResult<Vec<Token>> {
        let arg = self.consume_arg(None)?;
        let loc = arg.start.loc.clone();
        let s = match crate::mhchem::arg_tokens_with_resources(&arg.tokens, &self.allocation_budget)
        {
            Ok(s) => s,
            Err(e) => {
                self.tolerate(
                    RecoveryKind::FallbackLiteral,
                    ParseError::msg(e.to_string()),
                    Some(&loc),
                )?;
                return self.error_literal_tokens(cmd, loc);
            }
        };
        match crate::mhchem::chem_parse_str_with_resources(
            &s,
            mode,
            self.depth_budget.clone(),
            self.allocation_budget.clone(),
        ) {
            Ok(tex) => lex_string_to_stack_tokens(&tex, &self.allocation_budget),
            Err(e) => {
                self.tolerate(
                    RecoveryKind::FallbackLiteral,
                    ParseError::msg(format!("{cmd}: {e}")),
                    Some(&loc),
                )?;
                self.error_literal_tokens(&format!("{cmd}{{{s}}}"), loc)
            }
        }
    }

    pub fn set_macro(&mut self, name: String, def: MacroDefinition) {
        self.macros.set(name, def);
    }

    pub fn set_macro_global(&mut self, name: String, def: MacroDefinition) {
        self.macros.set_global(name, def);
    }

    pub fn set_text_macro(&mut self, name: &str, text: &str) {
        self.macros
            .set(name.to_string(), MacroDefinition::Text(text.to_string()));
    }

    pub fn get_macro(&self, name: &str) -> Option<&MacroDefinition> {
        self.macros.get(name)
    }

    /// Expand a list of tokens fully (for \edef/\xdef).
    pub fn expand_tokens(&mut self, tokens: Vec<Token>) -> ParseResult<Vec<Token>> {
        let nested = self.expand_tokens_depth > 0;
        let _guard = if nested {
            Some(
                self.depth_budget
                    .enter()
                    .map_err(|_| ParseError::recursion_limit_exceeded())?,
            )
        } else {
            None
        };

        self.expand_tokens_depth += 1;
        let saved_stack = std::mem::take(&mut self.stack);
        self.stack = tokens;

        let result: ParseResult<Vec<Token>> = (|| {
            let mut result = Vec::new();
            loop {
                if self.stack.is_empty() {
                    break;
                }
                let expanded = self.expand_once(false)?;
                if !expanded {
                    if let Some(tok) = self.stack.pop() {
                        if tok.is_eof() {
                            break;
                        }
                        result.push(tok);
                    }
                }
            }
            result.reverse();
            Ok(result)
        })();

        self.stack = saved_stack;
        self.expand_tokens_depth -= 1;
        result
    }

    pub fn switch_mode(&mut self, new_mode: Mode) {
        self.mode = new_mode;
    }

    pub fn begin_group(&mut self) {
        self.macros.begin_group();
    }

    pub fn end_group(&mut self) {
        self.macros.end_group();
    }

    pub fn end_groups(&mut self) {
        self.macros.end_groups();
    }

    /// Returns the topmost token on the stack, without expanding it.
    pub fn future(&mut self) -> &Token {
        if self.stack.is_empty() {
            let tok = self.lexer.lex();
            self.stack.push(tok);
        }
        self.stack.last().unwrap()
    }

    /// Remove and return the next unexpanded token.
    pub fn pop_token(&mut self) -> Token {
        self.future();
        self.stack.pop().unwrap()
    }

    /// Modify the top token's text on the stack (for \global prefix handling).
    pub fn set_top_text(&mut self, text: String) {
        self.future();
        if let Some(tok) = self.stack.last_mut() {
            tok.text = text;
        }
    }

    /// Push a token onto the stack.
    pub fn push_token(&mut self, token: Token) {
        self.stack.push(token);
    }

    /// Push multiple tokens onto the stack.
    pub fn push_tokens(&mut self, tokens: Vec<Token>) {
        self.stack.extend(tokens);
    }

    /// Consume all following space tokens, without expansion.
    pub fn consume_spaces(&mut self) {
        loop {
            let is_space = self.future().text == " ";
            if is_space {
                self.stack.pop();
            } else {
                break;
            }
        }
    }

    /// Expand the next token once, charging only newly constructed output.
    fn expand_once(&mut self, expandable_only: bool) -> ParseResult<bool> {
        let top_token = self.pop_token();
        let name = &top_token.text;
        if top_token.noexpand {
            self.push_token(top_token);
            return Ok(false);
        }
        let def = self.macros.get_shared(name).cloned();
        let Some(def) = def else {
            if expandable_only && name.starts_with('\\') && !self.is_defined(name) {
                self.tolerate(
                    RecoveryKind::UnknownCommand,
                    ParseError::new(
                        format!("Undefined control sequence: {}", name),
                        Some(&top_token),
                    ),
                    None,
                )?;
                self.push_token(top_token);
                return Ok(false);
            }
            self.push_token(top_token);
            return Ok(false);
        };
        // Function macros have historically bypassed active-character checks.
        if !matches!(&def.definition, MacroDefinition::Function(_)) && name.len() == 1 {
            let code = self.lexer_catcode(name.chars().next().unwrap());
            if code != 0 && code != 13 {
                self.push_token(top_token);
                return Ok(false);
            }
        }
        self.count_expansion(1)?;
        let tokens = match &def.definition {
            MacroDefinition::Function(handler) => handler(self)?,
            MacroDefinition::Text(text) => {
                let template = Template::Text(text);
                let args = self.consume_args(template.num_args())?;
                template.expand(args, &self.allocation_budget)?
            }
            MacroDefinition::Tokens { tokens, num_args } => {
                if *num_args == 0 {
                    self.allocation_budget
                        .charge(def.token_cost, "token macro body")?;
                    tokens.clone()
                } else {
                    let args = self.consume_args(*num_args)?;
                    Template::Tokens(tokens).expand(args, &self.allocation_budget)?
                }
            }
        };
        self.stack.extend(tokens);
        Ok(true)
    }

    fn expand_braket(&mut self, first_only: bool) -> ParseResult<Vec<Token>> {
        let mut args = self.consume_args(4)?.into_iter();
        let left = args.next().unwrap();
        let middle = args.next().unwrap();
        let double = args.next().unwrap();
        let right = args.next().unwrap();
        let content = self.consume_arg(None)?.tokens;
        let mut iter = content.into_iter().rev().peekable();
        let mut out = Vec::new();
        let mut depth = 0i32;
        let mut replaced = false;
        while let Some(t) = iter.next() {
            if t.text == "{" {
                depth += 1;
            } else if t.text == "}" {
                depth -= 1;
            } else if depth == 0 && t.text == "|" && !(first_only && replaced) {
                let replacement =
                    if !double.is_empty() && iter.peek().is_some_and(|t| t.text == "|") {
                        iter.next();
                        &double
                    } else {
                        &middle
                    };
                self.allocation_budget
                    .charge(token_cost(replacement), "braket replacement")?;
                out.extend(replacement.iter().rev().cloned());
                replaced = true;
                continue;
            }
            out.push(t);
        }
        let mut to_expand = right;
        to_expand.extend(out.into_iter().rev());
        to_expand.extend(left);
        self.begin_group();
        let result = self.expand_tokens(to_expand);
        self.end_group();
        result
    }

    /// Alias the immutable definition without copying a macro body.
    pub(crate) fn alias_macro(&mut self, name: &str, source: &str, global: bool) -> bool {
        let Some(def) = self.macros.get_shared(source).cloned() else {
            return false;
        };
        if global {
            self.macros.current.insert(name.to_string(), def);
        } else {
            self.macros.set_shared(name.to_string(), def);
        }
        true
    }

    fn lexer_catcode(&self, ch: char) -> u8 {
        self.lexer.get_catcode(ch)
    }

    fn count_expansion(&mut self, amount: usize) -> ParseResult<()> {
        self.expansion_count = self
            .expansion_count
            .checked_add(amount)
            .ok_or_else(|| ParseError::msg("Too many expansions"))?;
        self.allocation_budget.calls(self.expansion_count);
        if self.expansion_count > self.max_expand {
            Err(ParseError::msg(
                "Too many expansions: infinite loop or need to increase maxExpand setting",
            ))
        } else {
            Ok(())
        }
    }

    /// Recursively expand the next token until a non-expandable token is found.
    pub fn expand_next_token(&mut self) -> ParseResult<Token> {
        loop {
            let expanded = self.expand_once(false)?;
            if !expanded {
                let mut token = self.stack.pop().unwrap();
                if token.treat_as_relax {
                    token.text = self.allocation_budget.text("\\relax")?;
                }
                return Ok(token);
            }
        }
    }

    /// Consume a single argument from the token stream.
    pub fn consume_arg(&mut self, delims: Option<&[&str]>) -> ParseResult<ConsumedArg> {
        self.consume_arg_with(delims, SyncPolicy::Normal)
    }

    /// [`Self::consume_arg`] with an explicit sync policy for cutting an unclosed brace in
    /// tolerant mode.
    pub(crate) fn consume_arg_with(
        &mut self,
        delims: Option<&[&str]>,
        policy: SyncPolicy,
    ) -> ParseResult<ConsumedArg> {
        let expected_delim = delims.and_then(|d| d.last()).copied();
        let is_delimited = expected_delim.is_some();
        if !is_delimited {
            self.consume_spaces();
        }

        let start = self.future().clone();
        if self.is_tolerant() && !is_delimited && ends_argument(&start.text) {
            self.record_diagnostic(
                RecoveryKind::MissingArgument,
                format!("Missing argument before '{}'", start.text),
                &start.loc,
            );
            let placeholder_text = if self.mode == Mode::Math {
                "\\square"
            } else {
                "?"
            };
            let placeholder = Token::new(placeholder_text, start.loc.start, start.loc.start);
            return Ok(ConsumedArg {
                tokens: vec![placeholder],
                start: start.clone(),
                end: start,
            });
        }

        let mut tokens: Vec<Token> = Vec::new();
        let end_tok;

        loop {
            let tok = self.pop_token();

            if tok.text == "{" {
                tokens.push(tok);
                let offset = tokens.len();
                let scan = self.scan_balanced(policy);
                tokens.extend(scan.tokens);
                if scan.open == 0 {
                    tokens.push(scan.end.clone());
                    if !is_delimited {
                        end_tok = scan.end;
                        break;
                    }
                    continue;
                }
                // Unclosed brace: the EOF token is back in the stream.
                let eof = scan.end;
                if self.is_tolerant() {
                    if let Some((at, open)) = scan.cut {
                        // Hand the sync token and everything after it back to the caller.
                        end_tok = self.cut_at_sync_point(&mut tokens, (offset + at, open));
                        break;
                    }
                }
                self.tolerate(
                    RecoveryKind::UnclosedBrace,
                    ParseError::new("Unexpected end of input in a macro argument", Some(&eof)),
                    None,
                )?;
                for _ in 0..scan.open {
                    tokens.push(Token::new("}", eof.loc.start, eof.loc.start));
                }
                end_tok = eof;
                break;
            } else if tok.text == "}" {
                self.tolerate(
                    RecoveryKind::MissingArgument,
                    ParseError::new("Extra }", Some(&tok)),
                    None,
                )?;
                self.push_token(tok.clone());
                end_tok = tok;
                break;
            } else if tok.is_eof() {
                self.tolerate(
                    RecoveryKind::MissingArgument,
                    ParseError::new("Unexpected end of input in a macro argument", Some(&tok)),
                    None,
                )?;
                self.push_token(tok.clone());
                end_tok = tok;
                break;
            } else if self.is_tolerant()
                && is_delimited
                && ends_argument(&tok.text)
                && !delims.is_some_and(|d| d.contains(&tok.text.as_str()))
            {
                self.push_token(tok.clone());
                self.record_diagnostic(
                    RecoveryKind::MissingArgument,
                    format!(
                        "Expected '{}', got '{}'",
                        expected_delim.unwrap_or("]"),
                        tok.text
                    ),
                    &tok.loc,
                );
                end_tok = tok;
                break;
            }

            if !is_delimited {
                end_tok = tok.clone();
                tokens.push(tok);
                break;
            }

            if expected_delim == Some(tok.text.as_str()) {
                end_tok = tok;
                break;
            }
            tokens.push(tok);
        }

        if start.text == "{" && tokens.last().is_some_and(|t| t.text == "}") {
            tokens.pop();
            tokens.remove(0);
        }

        tokens.reverse();

        Ok(ConsumedArg {
            tokens,
            start,
            end: end_tok,
        })
    }

    /// Consume N arguments.
    fn consume_args(&mut self, num_args: usize) -> ParseResult<Vec<Vec<Token>>> {
        let mut args = Vec::new();
        for _ in 0..num_args {
            let arg = self.consume_arg(None)?;
            args.push(arg.tokens);
        }
        Ok(args)
    }

    /// Scan a function argument (optional or mandatory).
    /// Pushes an EOF token to mark the end, then pushes the argument tokens.
    pub fn scan_argument(&mut self, is_optional: bool) -> ParseResult<Option<Token>> {
        self.scan_argument_with(is_optional, SyncPolicy::Normal)
    }

    /// [`Self::scan_argument`] with an explicit sync policy (see [`SyncPolicy`]).
    pub(crate) fn scan_argument_with(
        &mut self,
        is_optional: bool,
        policy: SyncPolicy,
    ) -> ParseResult<Option<Token>> {
        let (arg, start_loc) = if is_optional {
            self.consume_spaces();
            if self.future().text != "[" {
                return Ok(None);
            }
            let start = self.pop_token();
            (self.consume_arg_with(Some(&["]"]), policy)?, start.loc)
        } else {
            let arg = self.consume_arg_with(None, policy)?;
            let start_loc = arg.start.loc.clone();
            (arg, start_loc)
        };
        let end_loc = arg.end.loc.clone();

        self.push_token(Token::new("EOF", end_loc.start, end_loc.end));
        self.push_tokens(arg.tokens);

        Ok(Some(Token {
            text: String::new(),
            loc: SourceLocation::range(&start_loc, &end_loc),
            noexpand: false,
            treat_as_relax: false,
        }))
    }

    /// Check if a command name is currently defined.
    pub fn is_defined(&self, name: &str) -> bool {
        self.macros.has(name)
            || FUNCTIONS.contains_key(name)
            || is_known_symbol(name)
            || IMPLICIT_COMMANDS.contains(&name)
    }

    /// Check if a command is expandable.
    pub fn is_expandable(&self, name: &str) -> bool {
        if let Some(_def) = self.macros.get(name) {
            return true;
        }
        if let Some(func) = FUNCTIONS.get(name) {
            return !func.primitive;
        }
        false
    }
}

pub struct ConsumedArg {
    pub tokens: Vec<Token>,
    pub start: Token,
    pub end: Token,
}

fn handle_newcommand(
    me: &mut MacroExpander,
    exists_ok: bool,
    nonexists_ok: bool,
) -> ParseResult<Vec<Token>> {
    let name_arg = me.consume_arg(None)?;
    // name_arg.tokens is reversed (stack order); last element = first token in original
    let name = name_arg
        .tokens
        .last()
        .map_or_else(String::new, |t| t.text.clone());

    let mut should_define = !(me.is_tolerant() && ends_argument(&name_arg.start.text));
    if should_define {
        let exists = me.is_defined(&name);
        if exists && !exists_ok {
            me.tolerate(
                RecoveryKind::MisplacedModifier,
                ParseError::msg(format!(
                    "\\newcommand{{{name}}} attempting to redefine {name}; use \\renewcommand"
                )),
                Some(&name_arg.start.loc),
            )?;
            should_define = false;
        } else if !exists && !nonexists_ok {
            me.tolerate(
                RecoveryKind::MisplacedModifier,
                ParseError::msg(format!(
                    "\\renewcommand{{{name}}} when command {name} does not yet exist; use \\newcommand"
                )),
                Some(&name_arg.start.loc),
            )?;
        }
    }

    me.consume_spaces();
    let mut num_args = 0usize;
    if me.future().text == "[" {
        me.pop_token();
        let narg_tok = me.pop_token();
        if me.is_tolerant() && ends_argument(&narg_tok.text) {
            let loc = narg_tok.loc.clone();
            me.push_token(narg_tok);
            me.record_diagnostic(
                RecoveryKind::MissingArgument,
                "Expected ] in \\newcommand",
                &loc,
            );
            return Ok(vec![]);
        }
        if me.is_tolerant() && narg_tok.text == "]" {
            // Empty [] -> 0 args, already consumed closing ]
        } else {
            num_args = narg_tok.text.parse().unwrap_or(0);
            let close = me.pop_token();
            if close.text != "]" {
                me.tolerate(
                    RecoveryKind::MissingArgument,
                    ParseError::msg("Expected ] in \\newcommand"),
                    Some(&close.loc),
                )?;
                if ends_argument(&close.text) || close.text == "{" {
                    me.push_token(close);
                }
            }
        }
        // KaTeX does not support LaTeX's `[n][default]` form. Reject it rather
        // than taking the `[` as the body and leaving the rest in the output.
        me.consume_spaces();
        if me.future().text == "[" {
            return Err(ParseError::new(
                "Optional argument defaults are not supported in \\newcommand",
                Some(me.future()),
            ));
        }
    }

    let body_arg = me.consume_arg(None)?;
    let tokens = body_arg.tokens;

    if should_define && (!me.is_tolerant() || !name.is_empty()) {
        me.set_macro(name, MacroDefinition::Tokens { tokens, num_args });
    }
    Ok(vec![])
}

fn is_known_symbol(name: &str) -> bool {
    use ratex_font::symbols;
    symbols::get_symbol(name, symbols::Mode::Math).is_some()
        || symbols::get_symbol(name, symbols::Mode::Text).is_some()
}

#[cfg(test)]
mod resource_tests;
