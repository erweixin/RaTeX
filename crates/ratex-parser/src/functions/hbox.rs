use std::collections::HashMap;

use crate::error::ParseResult;
use crate::functions::{define_function_full, ArgType, FunctionContext, FunctionSpec};
use crate::parse_node::{Mode, ParseNode, StyleStr};

pub fn register(map: &mut HashMap<&'static str, FunctionSpec>) {
    define_function_full(
        map,
        &["\\hbox"],
        "hbox",
        1,
        0,
        Some(vec![ArgType::Text]),
        false,
        true,
        true,
        false,
        true,
        handle_hbox,
    );

    define_function_full(
        map,
        &["\\mbox"],
        "hbox",
        1,
        0,
        Some(vec![ArgType::Text]),
        true,
        true,
        true,
        false,
        false,
        handle_mbox,
    );
}

fn handle_hbox(
    ctx: &mut FunctionContext,
    args: Vec<ParseNode>,
    _opt_args: Vec<Option<ParseNode>>,
) -> ParseResult<ParseNode> {
    Ok(ParseNode::HBox {
        mode: ctx.parser.mode,
        body: ParseNode::ord_argument(args.into_iter().next().unwrap()),
        loc: None,
    })
}

fn handle_mbox(
    ctx: &mut FunctionContext,
    args: Vec<ParseNode>,
    opt_args: Vec<Option<ParseNode>>,
) -> ParseResult<ParseNode> {
    let hbox = handle_hbox(ctx, args, opt_args)?;
    // In text, e.g. x_{\text{a\mbox{b}c}}, the outer command already chose the size.
    if ctx.parser.mode == Mode::Text {
        return Ok(hbox);
    }

    Ok(ParseNode::Styling {
        mode: Mode::Math,
        style: StyleStr::Text,
        body: vec![hbox],
        loc: None,
    })
}
