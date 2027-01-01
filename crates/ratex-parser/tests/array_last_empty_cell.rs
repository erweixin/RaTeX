use ratex_parser::parse;
use serde_json::Value;

fn array_rows(value: &Value) -> Option<&Vec<Value>> {
    match value {
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("array") {
                return map.get("body").and_then(Value::as_array);
            }
            map.values().find_map(array_rows)
        }
        Value::Array(items) => items.iter().find_map(array_rows),
        _ => None,
    }
}

fn rows(input: &str) -> Vec<Value> {
    let nodes = parse(input).unwrap_or_else(|e| panic!("{input}: {e}"));
    let value = serde_json::to_value(&nodes).unwrap();
    array_rows(&value)
        .unwrap_or_else(|| panic!("{input}: no array in {value}"))
        .clone()
}

fn env(name: &str, body: &str) -> String {
    let cols = if name == "array" { "{cc}" } else { "" };
    format!(r"\begin{{{name}}}{cols}{body}\end{{{name}}}")
}

#[test]
fn keeps_last_row_when_only_its_last_cell_is_empty() {
    for name in ["array", "pmatrix", "aligned"] {
        let input = env(name, r"a&\\b&");
        let actual = rows(&input);
        let expected = rows(&env(name, r"a&\\b&{}"));
        assert_eq!(actual.len(), 2, "{input}");
        assert_eq!(actual[1].as_array().unwrap().len(), 2, "{input}");
        assert!(
            serde_json::to_string(&actual[1][0])
                .unwrap()
                .contains("\"b\""),
            "{input}: {actual:?}"
        );
        assert_eq!(actual[1][0], expected[1][0], "{input}");

        assert_eq!(rows(&env(name, "b&")).len(), 1, "{name}");
    }
}

#[test]
fn still_removes_trailing_empty_rows() {
    for name in ["array", "pmatrix", "aligned"] {
        let input = env(name, r"a&b\\");
        assert_eq!(rows(&input).len(), 1, "{input}");
        let input = env(name, r"a&b\\c&d\\");
        assert_eq!(rows(&input).len(), 2, "{input}");
    }
}
