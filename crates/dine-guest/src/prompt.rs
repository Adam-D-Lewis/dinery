//! The prompt an agent's hook was handed, for `dine-guest hook prompt`:
//! the text at a JSON pointer in the hook's input. An agent that hands its
//! prompt as parts (`[{"type":"text","text":"..."}]`) has their text
//! joined; anything else is no prompt.

pub fn at(input: &str, pointer: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(input).ok()?;
    match v.pointer(pointer)? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(parts) => {
            let text: Vec<&str> = parts
                .iter()
                .filter(|p| p.get("type").is_none_or(|t| t == "text"))
                .filter_map(|p| p.get("text")?.as_str())
                .collect();
            (!text.is_empty()).then(|| text.join("\n"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::at;

    #[test]
    fn the_prompt_is_read_at_its_pointer_as_text_or_text_parts() {
        let claude = r#"{"hook_event_name":"UserPromptSubmit","prompt":"fix the build"}"#;
        assert_eq!(at(claude, "/prompt").as_deref(), Some("fix the build"));
        let qwen = r#"{"prompt":"@a.rs expanded","submitted_prompt":"@a.rs"}"#;
        assert_eq!(at(qwen, "/submitted_prompt").as_deref(), Some("@a.rs"));
        let parts = r#"{"prompt":[{"type":"text","text":"line one"},{"type":"image_url","image_url":"x"},{"type":"text","text":"line two"}]}"#;
        assert_eq!(at(parts, "/prompt").as_deref(), Some("line one\nline two"));
        assert_eq!(at(claude, "/missing"), None);
        assert_eq!(at(r#"{"prompt":7}"#, "/prompt"), None);
        assert_eq!(at("not json", "/prompt"), None);
        assert_eq!(at(r#"{"prompt":[]}"#, "/prompt"), None);
    }
}
