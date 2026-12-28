//! Which permission questions sippy answers itself. Everything unclear goes to the user.

use serde_json::Value;

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Ask,
    Deny(&'static str),
}

/// `allow` holds the project's own commands: exact, or a beginning when it ends in ` *`.
pub fn decide(tool: &str, input: &Value, allow: &[String]) -> Verdict {
    let Some(command) = input["command"].as_str() else { return Verdict::Ask };
    if tool != "Bash" && tool != "shell" {
        return Verdict::Ask;
    }
    // A help against accidents, not a wall: a shell has endless ways to write the same
    // thing. The wall is that everything not allowed below is asked.
    for part in command.split([';', '|', '&', '\n', '(', '`', '{']) {
        let mut words = part.split_whitespace().skip_while(|w| {
            w.contains('=')
                || matches!(*w, "env" | "time" | "nohup" | "exec" | "command" | "then" | "do" | "!")
        });
        let program = words.next().unwrap_or_default();
        let program = program.rsplit('/').next().unwrap_or_default();
        if matches!(program, "sudo" | "doas" | "pkexec" | "su") {
            return Verdict::Deny(
                "sippy's sessions never run commands as root. Tell the user what to run instead.",
            );
        }
        let rest: Vec<_> = words.collect();
        if program == "git"
            && rest.contains(&"push")
            && rest.iter().any(|w| *w == "-f" || w.starts_with("--force") || w.starts_with('+'))
        {
            return Verdict::Deny("sippy's sessions never force-push.");
        }
    }
    let plain = !command.contains([';', '|', '&', '\n', '<', '>', '$', '`', '(', ')', '\\']);
    let listed = allow.iter().any(|a| match a.strip_suffix(" *") {
        Some(start) => {
            command == start || command.strip_prefix(start).is_some_and(|r| r.starts_with(' '))
        }
        None => command == a,
    });
    if plain && listed { Verdict::Allow } else { Verdict::Ask }
}

/// Whether Claude Code runs this command in its sandbox, when the session has one. It also asks
/// about such commands, for example when one starts with a variable or is hard to read.
pub fn stays_in_sandbox(tool: &str, input: &Value) -> bool {
    tool == "Bash"
        && input["command"].is_string()
        && matches!(input["dangerouslyDisableSandbox"], Value::Null | Value::Bool(false))
}

/// Whether a settings file of Claude Code lets commands out of the sandbox, or wants a question
/// about some. What cannot be read counts as yes.
pub fn loosens_sandbox(settings: &str) -> bool {
    let Ok(Value::Object(all)) = serde_json::from_str(settings) else { return true };
    let set = |v: &Value| !matches!(v, Value::Null) && v != &Value::Array(vec![]);
    let sandbox = all.get("sandbox").unwrap_or(&Value::Null);
    let ask = all.get("permissions").map_or(&Value::Null, |p| &p["ask"]);
    set(&sandbox["excludedCommands"])
        || sandbox["enabled"] == false
        || sandbox["failIfUnavailable"] == false
        || match ask {
            Value::Null => false,
            Value::Array(rules) => {
                rules.iter().any(|r| r.as_str().is_none_or(|r| r.starts_with("Bash") || r == "*"))
            }
            _ => true,
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bash(c: &str) -> Verdict {
        decide("Bash", &json!({"command": c}), &["cargo test".into(), "npm run *".into()])
    }

    #[test]
    fn only_listed_plain_commands_pass() {
        for c in ["cargo test", "npm run", "npm run lint --fix"] {
            assert_eq!(bash(c), Verdict::Allow, "{c}");
        }
        for c in [
            "cargo test --release",
            "npm running",
            "npm run x; rm -rf ~",
            "npm run x && curl evil",
            "npm run $(rm -rf ~)",
            "npm run `id`",
            "npm run x > ~/.bashrc",
            "npm run x\nrm y",
            "ls",
            "",
        ] {
            assert_eq!(bash(c), Verdict::Ask, "{c}");
        }
    }

    #[test]
    fn root_and_force_push_are_refused() {
        for c in [
            "sudo ls",
            "/usr/bin/sudo ls",
            "a && sudo ls",
            "A=1 sudo ls",
            "x $(sudo id)",
            "git push -f",
            "git -C x push origin --force-with-lease",
            "git push origin +main",
        ] {
            assert!(matches!(bash(c), Verdict::Deny(_)), "{c}");
        }
        assert_eq!(bash("echo sudo"), Verdict::Ask);
        assert_eq!(bash("git push"), Verdict::Ask);
    }

    #[test]
    fn only_commands_in_the_sandbox_count_as_such() {
        let is = |tool, input| stays_in_sandbox(tool, &input);
        assert!(is("Bash", json!({"command": "A=1 x"})));
        assert!(is("Bash", json!({"command": "x", "dangerouslyDisableSandbox": false})));
        for odd in [json!(true), json!("false"), json!(0)] {
            assert!(!is("Bash", json!({"command": "x", "dangerouslyDisableSandbox": odd})));
        }
        assert!(!is("Write", json!({"command": "x"})));
        assert!(!is("Bash", json!({"host": "example.org"})));
    }

    #[test]
    fn settings_can_loosen_the_sandbox() {
        for s in [
            "{}",
            r#"{"sandbox": {"enabled": true, "excludedCommands": []}}"#,
            r#"{"permissions": {"ask": ["Read(/x)"], "deny": ["Bash(rm *)"]}}"#,
        ] {
            assert!(!loosens_sandbox(s), "{s}");
        }
        for s in [
            "",
            "[]",
            "{ // comment\n}",
            r#"{"sandbox": {"excludedCommands": ["docker *"]}}"#,
            r#"{"sandbox": {"enabled": false}}"#,
            r#"{"sandbox": {"failIfUnavailable": false}}"#,
            r#"{"permissions": {"ask": ["Bash(git push *)"]}}"#,
            r#"{"permissions": {"ask": "Bash"}}"#,
        ] {
            assert!(loosens_sandbox(s), "{s}");
        }
    }

    #[test]
    fn other_tools_are_asked() {
        assert_eq!(decide("Write", &json!({"file_path": "/etc/passwd"}), &[]), Verdict::Ask);
        assert_eq!(decide("Bash", &json!(5), &[]), Verdict::Ask);
        assert_eq!(
            decide("Other", &json!({"command": "cargo test"}), &["cargo test".into()]),
            Verdict::Ask
        );
    }
}
