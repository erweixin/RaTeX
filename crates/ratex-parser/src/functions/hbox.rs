use std::collections::HashMap;

use crate::error::ParseResult;
use crate::functions::{define_function_full, ArgType, FunctionContext, FunctionSpec};
use crate::parse_node::ParseNode;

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
        Some(vec![ArgType::HBox]),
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
    _opt_args: Vec<Option<ParseNode>>,
) -> ParseResult<ParseNode> {
    let arg = args.into_iter().next().unwrap();
    let mode = ctx.parser.mode;
    match arg {
        ParseNode::Styling {
            style, mut body, ..
        } if body.len() == 1 => {
            let inner = body.pop().unwrap();
            let hbox = ParseNode::HBox {
                mode,
                body: ParseNode::ord_argument(inner),
                loc: None,
            };
            Ok(ParseNode::Styling {
                mode,
                style,
                body: vec![hbox],
                loc: None,
            })
        }
        other => Ok(ParseNode::HBox {
            mode,
            body: ParseNode::ord_argument(other),
            loc: None,
        }),
    }
}
