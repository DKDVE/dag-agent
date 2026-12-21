//! Adds two integers given as text, e.g. `2 3`.

wit_bindgen::generate!({ path: "../wit", world: "tool" });

struct Tool;

impl Guest for Tool {
    fn run(input: String) -> Result<String, String> {
        let mut numbers = input
            .split_whitespace()
            .map(|x| x.parse::<i64>().map_err(|e| format!("{x}: {e}")));
        match (numbers.next(), numbers.next()) {
            (Some(a), Some(b)) => Ok((a? + b?).to_string()),
            _ => Err("give two integers".into()),
        }
    }
}

export!(Tool);
