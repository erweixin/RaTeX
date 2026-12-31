use std::collections::HashMap;

use crate::error::{ParseError, ParseResult, RecoveryKind};
use crate::functions::{define_function_full, FunctionContext, FunctionSpec};
use crate::parse_node::ParseNode;

pub fn register(map: &mut HashMap<&'static str, FunctionSpec>) {
    define_function_full(
        map,
        &["\\left"],
        "leftright",
        1,
        0,
        None,
        false,
        false,
        true,
        false,
        true, // primitive
        handle_left,
    );

    define_function_full(
        map,
        &["\\right"],
        "leftright-right",
        1,
        0,
        None,
        false,
        false,
        true,
        false,
        true, // primitive
        handle_right,
    );

    define_function_full(
        map,
        &["\\middle"],
        "middle",
        1,
        0,
        None,
        false,
        false,
        true,
        false,
        true,
        handle_middle,
    );
}

fn handle_left(
    ctx: &mut FunctionContext,
    args: Vec<ParseNode>,
    _opt_args: Vec<Option<ParseNode>>,
) -> ParseResult<ParseNode> {
    let delim = get_delim_text(ctx.parser, &args[0], RecoveryKind::UnclosedLeftDelim)?;

    let break_token = if ctx.parser.is_tolerant() {
        ctx.break_on_token_text.clone()
    } else {
        None
    };

    ctx.parser.leftright_depth += 1;
    let body = ctx.parser.parse_expression(false, break_token.as_deref());
    ctx.parser.leftright_depth -= 1;
    let body = body?;

    // Expect \right without consuming it yet so parse_function handles \right<delim>
    let (right, right_color) = match ctx.parser.expect("\\right", false) {
        Ok(()) => match ctx.parser.parse_function(None, None)? {
            Some(ParseNode::LeftRightRight { delim, color, .. }) => (delim, color),
            _ => {
                let loc = ctx.token.as_ref().map(|t| t.loc.clone());
                ctx.parser.tolerate(
                    RecoveryKind::UnclosedLeftDelim,
                    ParseError::msg("Expected \\right after \\left"),
                    loc.as_ref(),
                )?;
                (".".to_string(), None)
            }
        },
        Err(e) => {
            ctx.parser
                .tolerate(RecoveryKind::UnclosedLeftDelim, e, None)?;
            (".".to_string(), None)
        }
    };

    Ok(ParseNode::LeftRight {
        mode: ctx.parser.mode,
        body,
        left: delim,
        right,
        right_color,
        loc: None,
    })
}

fn handle_right(
    ctx: &mut FunctionContext,
    args: Vec<ParseNode>,
    _opt_args: Vec<Option<ParseNode>>,
) -> ParseResult<ParseNode> {
    let delim = get_delim_text(ctx.parser, &args[0], RecoveryKind::UnmatchedRightDelim)?;

    Ok(ParseNode::LeftRightRight {
        mode: ctx.parser.mode,
        delim,
        color: None,
        loc: None,
    })
}

fn handle_middle(
    ctx: &mut FunctionContext,
    args: Vec<ParseNode>,
    _opt_args: Vec<Option<ParseNode>>,
) -> ParseResult<ParseNode> {
    let delim = get_delim_text(ctx.parser, &args[0], RecoveryKind::UnmatchedRightDelim)?;

    if ctx.parser.leftright_depth <= 0 {
        let loc = ctx.token.as_ref().map(|t| t.loc.clone());
        ctx.parser.tolerate(
            RecoveryKind::UnmatchedRightDelim,
            ParseError::msg("\\middle must be within \\left and \\right"),
            loc.as_ref(),
        )?;
        return Ok(ctx.parser.error_literal(&format!("\\middle{}", delim), loc));
    }

    Ok(ParseNode::Middle {
        mode: ctx.parser.mode,
        delim,
        loc: None,
    })
}

fn get_delim_text(
    parser: &mut crate::parser::Parser,
    node: &ParseNode,
    kind: RecoveryKind,
) -> ParseResult<String> {
    if let Some(text) = node.symbol_text() {
        return Ok(text.to_string());
    }
    parser.tolerate(
        kind,
        ParseError::msg(format!("Invalid delimiter type '{}'", node.type_name())),
        None,
    )?;
    Ok(".".to_string())
}
