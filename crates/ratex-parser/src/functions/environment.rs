use std::collections::HashMap;

use crate::environments::{EnvContext, ENVIRONMENTS};
use crate::error::{ParseError, ParseResult, RecoveryKind};
use crate::functions::{define_function_full, ArgType, FunctionContext, FunctionSpec};
use crate::parse_node::ParseNode;

pub fn register(map: &mut HashMap<&'static str, FunctionSpec>) {
    define_function_full(
        map,
        &["\\begin", "\\end"],
        "environment",
        1,
        0,
        Some(vec![ArgType::Text]),
        true,
        true,
        true,
        false,
        false,
        handle_begin_end,
    );

    define_function_full(
        map,
        &["\\hline", "\\hdashline"],
        "text",
        0,
        0,
        None,
        false,
        true,
        true,
        false,
        false,
        handle_hline,
    );
}

fn extract_env_name(name_group: &ParseNode) -> ParseResult<String> {
    match name_group {
        ParseNode::OrdGroup { body, .. } => {
            let mut env_name = String::new();
            for node in body {
                match node {
                    ParseNode::TextOrd { text, .. } | ParseNode::MathOrd { text, .. } => {
                        env_name.push_str(text);
                    }
                    ParseNode::Atom { text, .. } => {
                        env_name.push_str(text);
                    }
                    _ => {
                        return Err(ParseError::msg(format!(
                            "Invalid environment name character: {:?}",
                            node.type_name()
                        )));
                    }
                }
            }
            Ok(env_name)
        }
        _ => Err(ParseError::msg("Invalid environment name")),
    }
}

fn handle_begin_end(
    ctx: &mut FunctionContext,
    args: Vec<ParseNode>,
    _opt_args: Vec<Option<ParseNode>>,
) -> ParseResult<ParseNode> {
    let name_group = &args[0];
    let env_name = match extract_env_name(name_group) {
        Ok(name) => name,
        Err(e) => {
            let loc = ctx.token.as_ref().map(|t| t.loc.clone());
            ctx.parser
                .tolerate(RecoveryKind::UnclosedEnvironment, e, loc.as_ref())?;
            return Ok(ctx.parser.error_literal(&ctx.func_name, loc));
        }
    };

    if ctx.func_name == "\\begin" {
        // Allow all registered environments to parse; display vs inline is a layout concern.
        // (KaTeX rejects align/equation in inline $...$; we parse them and let layout decide.)
        let env = match ENVIRONMENTS.get(env_name.as_str()) {
            Some(env) => env,
            None => {
                let loc = ctx.token.as_ref().map(|t| t.loc.clone());
                let is_placeholder = env_name == "?" || env_name == "\\square";
                let kind = if is_placeholder {
                    RecoveryKind::UnclosedEnvironment
                } else {
                    RecoveryKind::UnknownCommand
                };
                ctx.parser.tolerate(
                    kind,
                    ParseError::msg(format!("No such environment: {}", env_name)),
                    loc.as_ref(),
                )?;
                let literal = if is_placeholder {
                    "\\begin".to_string()
                } else {
                    format!("\\begin{{{}}}", env_name)
                };
                return Ok(ctx.parser.error_literal(&literal, loc));
            }
        };

        // Parse environment arguments if any
        let mut env_args = Vec::new();
        for _ in 0..env.num_args {
            let arg = ctx.parser.parse_argument_group(false, None)?;
            match arg {
                Some(a) => env_args.push(a),
                None => {
                    return Err(ParseError::msg(format!(
                        "Expected argument to \\begin{{{}}}",
                        env_name
                    )));
                }
            }
        }

        let mut env_ctx = EnvContext {
            mode: ctx.parser.mode,
            env_name: env_name.clone(),
            parser: ctx.parser,
        };

        let result = (env.handler)(&mut env_ctx, env_args, Vec::new())?;

        // Expect \end, without consuming it yet so parse_function handles \end{name}
        if let Err(e) = ctx.parser.expect("\\end", false) {
            ctx.parser
                .tolerate(RecoveryKind::UnclosedEnvironment, e, None)?;
            return Ok(result);
        }

        let next_loc = ctx.parser.fetch_ref()?.loc.clone();
        let end_node = ctx.parser.parse_function(None, None)?;
        match &end_node {
            Some(ParseNode::Environment { name: end_name, .. }) => {
                if *end_name != env_name {
                    ctx.parser.tolerate(
                        RecoveryKind::TableStructure,
                        ParseError::msg(format!(
                            "Mismatch: \\begin{{{}}} matched by \\end{{{}}}",
                            env_name, end_name
                        )),
                        Some(&next_loc),
                    )?;
                }
            }
            _ => {
                ctx.parser.tolerate(
                    RecoveryKind::UnclosedEnvironment,
                    ParseError::msg("Expected \\end after environment body"),
                    Some(&next_loc),
                )?;
            }
        }

        Ok(result)
    } else {
        // \end handler
        Ok(ParseNode::Environment {
            mode: ctx.parser.mode,
            name: env_name,
            name_group: Box::new(name_group.clone()),
            loc: None,
        })
    }
}

fn handle_hline(
    ctx: &mut FunctionContext,
    _args: Vec<ParseNode>,
    _opt_args: Vec<Option<ParseNode>>,
) -> ParseResult<ParseNode> {
    let loc = ctx.token.as_ref().map(|t| t.loc.clone());
    ctx.parser.tolerate(
        RecoveryKind::TableStructure,
        ParseError::msg(format!(
            "{} valid only within array environment",
            ctx.func_name
        )),
        loc.as_ref(),
    )?;
    Ok(ctx.parser.error_literal(&ctx.func_name, loc))
}
