use std::collections::HashMap;

use ratex_lexer::token::Token;

use crate::error::{ParseError, ParseResult, RecoveryKind};
use crate::functions::{define_function_full, FunctionContext, FunctionSpec};
use crate::macro_expander::MacroDefinition;
use crate::parse_node::ParseNode;
use crate::recovery::ends_argument;

static GLOBAL_MAP: &[(&str, &str)] = &[
    ("\\global", "\\global"),
    ("\\long", "\\\\globallong"),
    ("\\\\globallong", "\\\\globallong"),
    ("\\def", "\\gdef"),
    ("\\gdef", "\\gdef"),
    ("\\edef", "\\xdef"),
    ("\\xdef", "\\xdef"),
    ("\\let", "\\\\globallet"),
    ("\\futurelet", "\\\\globalfuture"),
];

fn global_version(name: &str) -> Option<&'static str> {
    GLOBAL_MAP.iter().find(|(k, _)| *k == name).map(|(_, v)| *v)
}

fn check_control_sequence(text: &str) -> ParseResult<()> {
    if matches!(text, "\\" | "{" | "}" | "$" | "&" | "#" | "^" | "_" | "EOF") {
        return Err(ParseError::msg("Expected a control sequence"));
    }
    Ok(())
}

enum Recovered<T> {
    Value(T),
    Fallback(ParseNode),
}

/// Pop the target control-sequence name for `\def`, `\let`, or `\futurelet`.
/// In tolerant mode, an invalid name restores any boundary token, records the
/// diagnostic, and returns `Recovered::Fallback`.
fn pop_control_sequence(ctx: &mut FunctionContext) -> ParseResult<Recovered<String>> {
    let name_tok = ctx.parser.gullet.pop_token();
    let name = name_tok.text.clone();
    if let Err(e) = check_control_sequence(&name) {
        let loc = name_tok.loc.clone();
        ctx.parser
            .tolerate(RecoveryKind::MissingArgument, e, Some(&loc))?;
        if ends_argument(&name_tok.text) {
            ctx.parser.gullet.push_token(name_tok);
        }
        return Ok(Recovered::Fallback(
            ctx.parser.error_literal(&ctx.func_name, Some(loc)),
        ));
    }
    Ok(Recovered::Value(name))
}

/// If tolerant mode hits EOF on `tok`, restore `tok` (and any preceding token
/// `extra`) to the gullet, record a diagnostic, and return `Recovered::Fallback`.
fn recover_eof_token(
    ctx: &mut FunctionContext,
    name: &str,
    message: &str,
    tok: Token,
    extra: Option<&Token>,
) -> Recovered<Token> {
    if ctx.parser.is_tolerant() && tok.is_eof() {
        let loc = tok.loc.clone();
        ctx.parser.gullet.push_token(tok);
        if let Some(prev) = extra {
            ctx.parser.gullet.push_token(prev.clone());
        }
        ctx.parser
            .record_diagnostic(RecoveryKind::MissingArgument, message, Some(&loc));
        return Recovered::Fallback(
            ctx.parser
                .error_literal(&format!("{}{}", ctx.func_name, name), Some(loc)),
        );
    }
    Recovered::Value(tok)
}

pub fn register(map: &mut HashMap<&'static str, FunctionSpec>) {
    // Prefix commands: \global, \long
    define_function_full(
        map,
        &["\\global", "\\long", "\\\\globallong"],
        "internal",
        0,
        0,
        None,
        false,
        true,
        true,
        false,
        false,
        handle_prefix,
    );

    // \def, \gdef, \edef, \xdef
    define_function_full(
        map,
        &["\\def", "\\gdef", "\\edef", "\\xdef"],
        "internal",
        0,
        0,
        None,
        false,
        true,
        true,
        false,
        true,
        handle_def,
    );

    // \let
    define_function_full(
        map,
        &["\\let", "\\\\globallet"],
        "internal",
        0,
        0,
        None,
        false,
        true,
        true,
        false,
        true,
        handle_let,
    );

    // \futurelet
    define_function_full(
        map,
        &["\\futurelet", "\\\\globalfuture"],
        "internal",
        0,
        0,
        None,
        false,
        true,
        true,
        false,
        true,
        handle_futurelet,
    );
}

fn handle_prefix(
    ctx: &mut FunctionContext,
    _args: Vec<ParseNode>,
    _opt_args: Vec<Option<ParseNode>>,
) -> ParseResult<ParseNode> {
    let mut force_global = matches!(ctx.func_name.as_str(), "\\global" | "\\\\globallong");

    loop {
        ctx.parser.consume_spaces()?;
        let mut next_tok = ctx.parser.fetch()?.clone();
        let token_text = next_tok.text.clone();

        match token_text.as_str() {
            "\\global" => {
                force_global = true;
                ctx.parser.consume();
            }
            "\\long" => {
                ctx.parser.consume();
            }
            "\\\\globallong" => {
                force_global = true;
                ctx.parser.consume();
            }
            _ => {
                if let Some(global_ver) = global_version(&token_text) {
                    if force_global {
                        next_tok.text = global_ver.to_string();
                        ctx.parser.gullet.push_token(next_tok);
                        ctx.parser.consume();
                    }
                    if let Some(node) = ctx.parser.parse_function(None, None)? {
                        return Ok(node);
                    }
                }
                let loc = ctx.token.as_ref().map(|t| t.loc.clone());
                ctx.parser.tolerate(
                    RecoveryKind::MisplacedModifier,
                    ParseError::msg("Invalid token after macro prefix"),
                    loc.as_ref(),
                )?;
                return Ok(ctx.parser.error_literal(&ctx.func_name, loc));
            }
        }
    }
}

fn handle_def(
    ctx: &mut FunctionContext,
    _args: Vec<ParseNode>,
    _opt_args: Vec<Option<ParseNode>>,
) -> ParseResult<ParseNode> {
    let name = match pop_control_sequence(ctx)? {
        Recovered::Value(name) => name,
        Recovered::Fallback(node) => return Ok(node),
    };

    let mut num_args = 0usize;
    let mut insert_brace = false;
    let mut valid_params = true;

    // Parse parameter text: read tokens until `{`
    while ctx.parser.gullet.future().text != "{" {
        let tok = ctx.parser.gullet.pop_token();
        if tok.text == "#" {
            if ctx.parser.gullet.future().text == "{" {
                insert_brace = true;
                break;
            }
            let num_tok = ctx.parser.gullet.pop_token();
            let n: usize = match num_tok.text.parse() {
                Ok(n) => n,
                Err(_) => {
                    let loc = num_tok.loc.clone();
                    ctx.parser.tolerate(
                        RecoveryKind::MissingArgument,
                        ParseError::msg(format!("Invalid argument number \"{}\"", num_tok.text)),
                        Some(&loc),
                    )?;
                    let is_bound = ends_argument(&num_tok.text);
                    if num_tok.text == "{" || is_bound {
                        ctx.parser.gullet.push_token(num_tok);
                    }
                    valid_params = false;
                    if is_bound {
                        return Ok(ctx
                            .parser
                            .error_literal(&format!("{}{}", ctx.func_name, name), Some(loc)));
                    }
                    continue;
                }
            };
            if n != num_args + 1 {
                ctx.parser.tolerate(
                    RecoveryKind::MissingArgument,
                    ParseError::msg(format!("Argument number \"{}\" out of order", n)),
                    Some(&num_tok.loc),
                )?;
                valid_params = false;
                continue;
            }
            num_args += 1;
        } else if tok.is_eof() || (ctx.parser.is_tolerant() && ends_argument(&tok.text)) {
            let loc = tok.loc.clone();
            ctx.parser.tolerate(
                RecoveryKind::MissingArgument,
                ParseError::msg("Expected a macro definition"),
                Some(&loc),
            )?;
            ctx.parser.gullet.push_token(tok);
            return Ok(ctx
                .parser
                .error_literal(&format!("{}{}", ctx.func_name, name), Some(loc)));
        }
        // Delimiter tokens between parameters are consumed but not stored
        // (simplified: we don't support delimited macros with inter-parameter text)
    }

    let arg = ctx.parser.gullet.consume_arg(None)?;
    let mut tokens = arg.tokens;

    if insert_brace {
        let brace_tok = Token::new("{", 0, 0);
        tokens.push(brace_tok);
    }

    if ctx.func_name == "\\edef" || ctx.func_name == "\\xdef" {
        tokens.reverse();
        tokens = ctx.parser.gullet.expand_tokens(tokens)?;
    }

    if valid_params {
        let is_global_def = ctx.func_name == "\\gdef" || ctx.func_name == "\\xdef";
        let def = MacroDefinition::Tokens { tokens, num_args };
        if is_global_def {
            ctx.parser.gullet.set_macro_global(name, def);
        } else {
            ctx.parser.gullet.set_macro(name, def);
        }
    }

    Ok(ParseNode::Internal {
        mode: ctx.parser.mode,
        loc: None,
    })
}

fn handle_let(
    ctx: &mut FunctionContext,
    _args: Vec<ParseNode>,
    _opt_args: Vec<Option<ParseNode>>,
) -> ParseResult<ParseNode> {
    let name = match pop_control_sequence(ctx)? {
        Recovered::Value(name) => name,
        Recovered::Fallback(node) => return Ok(node),
    };

    ctx.parser.gullet.consume_spaces();

    // Consume optional `=`
    let mut tok = ctx.parser.gullet.pop_token();
    if tok.text == "=" {
        tok = ctx.parser.gullet.pop_token();
        if tok.text == " " {
            tok = ctx.parser.gullet.pop_token();
        }
    }

    let tok = match recover_eof_token(ctx, &name, "Expected token in \\let", tok, None) {
        Recovered::Value(tok) => tok,
        Recovered::Fallback(node) => return Ok(node),
    };

    let is_global = ctx.func_name == "\\\\globallet";
    let_command(ctx, &name, tok, is_global);

    Ok(ParseNode::Internal {
        mode: ctx.parser.mode,
        loc: None,
    })
}

fn handle_futurelet(
    ctx: &mut FunctionContext,
    _args: Vec<ParseNode>,
    _opt_args: Vec<Option<ParseNode>>,
) -> ParseResult<ParseNode> {
    let name = match pop_control_sequence(ctx)? {
        Recovered::Value(name) => name,
        Recovered::Fallback(node) => return Ok(node),
    };

    let middle = ctx.parser.gullet.pop_token();
    let middle = match recover_eof_token(ctx, &name, "Expected token in \\futurelet", middle, None)
    {
        Recovered::Value(tok) => tok,
        Recovered::Fallback(node) => return Ok(node),
    };

    let tok = ctx.parser.gullet.pop_token();
    let tok = match recover_eof_token(
        ctx,
        &name,
        "Expected token in \\futurelet",
        tok,
        Some(&middle),
    ) {
        Recovered::Value(tok) => tok,
        Recovered::Fallback(node) => return Ok(node),
    };

    let is_global = ctx.func_name == "\\\\globalfuture";
    let_command(ctx, &name, tok.clone(), is_global);

    ctx.parser.gullet.push_token(tok);
    ctx.parser.gullet.push_token(middle);

    Ok(ParseNode::Internal {
        mode: ctx.parser.mode,
        loc: None,
    })
}

fn let_command(ctx: &mut FunctionContext, name: &str, mut tok: Token, global: bool) {
    if ctx.parser.gullet.alias_macro(name, &tok.text, global) {
        return;
    }
    tok.noexpand = true;
    let def = MacroDefinition::Tokens {
        tokens: vec![tok],
        num_args: 0,
    };

    if global {
        ctx.parser.gullet.set_macro_global(name.to_string(), def);
    } else {
        ctx.parser.gullet.set_macro(name.to_string(), def);
    }
}
