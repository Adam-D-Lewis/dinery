//! Gemini CLI's prompt, for its BeforeAgent hook. The hook's `prompt` has
//! each `@file` it names expanded into the file's text; the text the person
//! typed is the session's last user entry in `logs.json`, which Gemini CLI
//! 0.68.0 writes just before it runs the hook, next to the `chats` folder
//! that holds the hook's `transcript_path`.

use std::path::Path;

pub fn prompt(input: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(input).ok()?;
    let typed = (|| {
        let session = v["session_id"].as_str()?;
        let logs = Path::new(v["transcript_path"].as_str()?)
            .parent()?
            .parent()?
            .join("logs.json");
        let all: serde_json::Value = serde_json::from_slice(&std::fs::read(logs).ok()?).ok()?;
        all.as_array()?
            .iter()
            .rev()
            .find(|e| e["type"] == "user" && e["sessionId"] == session)?["message"]
            .as_str()
            .map(str::to_owned)
    })();
    typed.or_else(|| v["prompt"].as_str().map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::prompt;

    #[test]
    fn the_typed_prompt_comes_from_the_log_not_the_expanded_one() {
        let dir = std::env::temp_dir().join(format!("dine-gemini-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("chats")).unwrap();
        let logs = serde_json::json!([
            {"sessionId": "s1", "messageId": 0, "type": "user", "message": "check @notes.txt now"},
            {"sessionId": "s2", "messageId": 0, "type": "user", "message": "another session"},
        ]);
        std::fs::write(dir.join("logs.json"), logs.to_string()).unwrap();
        let hook = |session: &str| {
            serde_json::json!({
                "session_id": session,
                "transcript_path": dir.join("chats/session-1.jsonl"),
                "prompt": "check @notes.txt now\n--- Content from referenced files ---",
            })
            .to_string()
        };
        assert_eq!(prompt(&hook("s1")).as_deref(), Some("check @notes.txt now"));
        // No entry of its own: the hook's prompt, as it was handed.
        assert_eq!(
            prompt(&hook("s3")).as_deref(),
            Some("check @notes.txt now\n--- Content from referenced files ---")
        );
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(prompt(&hook("s1")).unwrap().contains("referenced files"));
    }
}
