//! Diff previews for file-edit tool calls that are waiting for user approval.

use serde_json::Value;

const MAX_PREVIEW_LINES: usize = 60;

/// Returns a simple `- old` / `+ new` preview for edit-like tools, or `None`
/// when the tool does not modify files.
pub fn edit_preview(tool: &str, input: &Value) -> Option<String> {
    match tool.to_ascii_lowercase().as_str() {
        "edit" => {
            let old = field(input, &["old_string", "oldString"])?;
            let new = field(input, &["new_string", "newString"]).unwrap_or("");
            Some(render_edit(old, new))
        }
        "multiedit" => {
            let edits = input.get("edits").and_then(Value::as_array)?;
            let mut parts = Vec::new();
            for edit in edits {
                let old = field(edit, &["old_string", "oldString"]).unwrap_or("");
                let new = field(edit, &["new_string", "newString"]).unwrap_or("");
                parts.push(render_edit(old, new));
            }
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("\n"))
            }
        }
        "write" => {
            let content = field(input, &["content"])?;
            Some(render_write(content))
        }
        "patch" | "apply_patch" => field(input, &["patchText", "patch", "input"]).map(truncate_lines),
        _ => None,
    }
}

/// Short human-readable target for a tool call: the command for shells, the
/// file path for edits, or the tool's own description.
pub fn tool_target(tool: &str, input: &Value) -> Option<String> {
    let name = tool.to_ascii_lowercase();
    let keys: &[&str] = match name.as_str() {
        "bash" | "shell" | "powershell" => &["command"],
        "edit" | "write" | "multiedit" | "read" | "patch" | "apply_patch" => {
            &["file_path", "filePath", "path"]
        }
        _ => &["description", "command", "file_path", "path"],
    };
    field(input, keys).map(str::to_string)
}

fn field<'a>(input: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(value) = input.get(*key).and_then(Value::as_str) {
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

fn render_edit(old: &str, new: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in old.lines() {
        lines.push(format!("- {line}"));
    }
    for line in new.lines() {
        lines.push(format!("+ {line}"));
    }
    truncate_lines(&lines.join("\n"))
}

fn render_write(content: &str) -> String {
    let lines: Vec<String> = content.lines().map(|line| format!("+ {line}")).collect();
    truncate_lines(&lines.join("\n"))
}

fn truncate_lines(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= MAX_PREVIEW_LINES {
        return text.to_string();
    }
    let mut out = lines[..MAX_PREVIEW_LINES].join("\n");
    out.push_str(&format!("\n… ({} more lines)", lines.len() - MAX_PREVIEW_LINES));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn previews_claude_edit_and_write_inputs() {
        let edit = json!({"file_path": "src/app.js", "old_string": "return 1;", "new_string": "return 2;"});
        assert_eq!(
            edit_preview("Edit", &edit).as_deref(),
            Some("- return 1;\n+ return 2;")
        );
        let write = json!({"file_path": "new.txt", "content": "one\ntwo"});
        assert_eq!(
            edit_preview("Write", &write).as_deref(),
            Some("+ one\n+ two")
        );
        assert_eq!(edit_preview("Bash", &json!({"command": "rm -rf build"})), None);
    }

    #[test]
    fn previews_opencode_edit_and_write_inputs() {
        let edit = json!({"path": "note.txt", "oldString": "line two", "newString": "line TWO"});
        assert_eq!(
            edit_preview("edit", &edit).as_deref(),
            Some("- line two\n+ line TWO")
        );
        let write = json!({"path": "hello.txt", "content": "hi from opencode"});
        assert_eq!(
            edit_preview("write", &write).as_deref(),
            Some("+ hi from opencode")
        );
        assert_eq!(edit_preview("shell", &json!({"command": "echo hi"})), None);
    }

    #[test]
    fn truncates_long_previews_and_extracts_targets() {
        let long: String = (0..80).map(|i| format!("line {i}\n")).collect();
        let preview = edit_preview("Write", &json!({"path": "big.txt", "content": long})).expect("preview");
        assert!(preview.contains("more lines"), "preview: {preview}");
        assert_eq!(
            tool_target("Bash", &json!({"command": "rm -rf build"})).as_deref(),
            Some("rm -rf build")
        );
        assert_eq!(
            tool_target("Edit", &json!({"file_path": "src/app.js"})).as_deref(),
            Some("src/app.js")
        );
        assert_eq!(
            tool_target("edit", &json!({"path": "note.txt"})).as_deref(),
            Some("note.txt")
        );
    }
}
