use ratex_parser::parser::{parse, parse_with_options};
use ratex_parser::ParseOptions;
use std::io::{self, BufRead, Write};

fn parse_cli_options() -> Result<ParseOptions, String> {
    let mut options = ParseOptions::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--no-throw-on-error" => options.throw_on_error = false,
            "--error-color" => {
                let color = args
                    .next()
                    .ok_or_else(|| "--error-color requires a value".to_string())?;
                options.error_color = color;
            }
            _ if arg.starts_with("--error-color=") => {
                options.error_color = arg["--error-color=".len()..].to_string();
            }
            other => return Err(format!("Unknown argument: {}", other)),
        }
    }
    Ok(options)
}

fn main() {
    let options = match parse_cli_options() {
        Ok(opts) => opts,
        Err(msg) => {
            eprintln!("error: {}", msg);
            std::process::exit(2);
        }
    };

    let stdin = io::stdin();
    let mut out = io::stdout().lock();

    for line in stdin.lock().lines().map_while(Result::ok) {
        let expr = line.trim().to_string();
        if expr.is_empty() {
            continue;
        }

        let res = if options.throw_on_error {
            parse(&expr)
        } else {
            parse_with_options(&expr, &options)
        };

        match res {
            Ok(ast) => {
                let json = serde_json::to_string(&ast).unwrap_or_else(|e| {
                    format!(r#"{{"error":true,"message":"{}","input":"{}"}}"#, e, expr)
                });
                writeln!(out, "{}", json).expect("write");
            }
            Err(e) => {
                let err = serde_json::json!({
                    "error": true,
                    "message": e.to_string(),
                    "input": expr,
                });
                writeln!(out, "{}", err).expect("write");
            }
        }
    }
}
