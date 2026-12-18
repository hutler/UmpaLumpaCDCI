//! Project data is hostile. Construct the outgoing document from scratch,
//! without copying log strings, filenames, code, YAML or previous answers.
use super::{Config, Error, Provider, REJECTED};
use serde_json::{Value, json};

const EXPLAIN: &str = "Explain the first compiler error by kind. Give one plausible cause and one verification step. For an undeclared identifier check the spelling, declaration and scope. No source names are available. Never invent names or claim to perform actions. If the facts are insufficient say so.";
const GENERATE: &str = "Output only a Smelter YAML build plan. Top-level fields: version and jobs. Use version: 1. Each job has command as a list of strings. No publish, secrets, sources, workflow syntax or comments. Example:\nversion: 1\njobs:\n  check:\n    command: [cmake, --version]";

fn label<'a>(v: &Value, allowed: &[&'a str]) -> Option<&'a str> {
    allowed.iter().copied().find(|&item| v == item)
}

fn category(v: &Value) -> Option<&'static str> {
    let message = v.as_str()?.to_lowercase();
    [
        ("not found", "missing dependency"),
        ("no such file", "missing file"),
        ("cannot open", "cannot open file"),
        ("undeclared", "undeclared name"),
        ("not declared", "undeclared name"),
        ("unresolved external", "link error"),
        ("undefined reference", "link error"),
        ("syntax error", "syntax error"),
        ("expected", "syntax error"),
        ("cannot convert", "type mismatch"),
        ("incompatible", "incompatible types"),
        ("shader", "shader compilation"),
        ("out of memory", "out of memory"),
        ("permission denied", "access denied"),
        ("timeout", "timeout"),
    ]
    .into_iter()
    .find(|(needle, _)| message.contains(needle))
    .map(|(_, class)| class)
}

fn issue_summary(issue: &Value) -> Value {
    let kind = match issue["code"].as_str() {
        Some("C2065" | "C3861") => Some("undeclared identifier"),
        Some("C2143") => Some("syntax error"),
        Some("LNK2001" | "LNK2019") => Some("link error"),
        _ => category(&issue["message"]),
    };
    let codes = [
        // Small models can mistake an undeclared-name diagnostic number for
        // the missing name itself. Keep C2065/C3861 in the original report.
        "C1083", "C2143", "C2664", "C4430", "LNK2001", "LNK2019", "LNK1120", "MSB3073",
    ];
    json!({
        "tool":label(&issue["tool"], &["msvc","clang","unreal","cmake","unity"]),
        "severity":label(&issue["severity"], &["error","warning","fatal"]),
        "compiler_error_code":label(&issue["code"], &codes),
        "kind":kind,
        "new":issue["is_new"].as_bool(),
        "count":issue["count"].as_u64()
    })
}

fn facts(report: &Value) -> Value {
    let issues: Vec<_> = report["errors"]
        .as_array()
        .into_iter()
        .flatten()
        .take(6)
        .map(issue_summary)
        .collect();
    let metrics = &report["metrics"];
    json!({
        "status":label(&report["status"], &["failed","succeeded","running","cancelled","queued","lost","cancelling"]),
        "issues":issues,
        "errors":metrics["error_count"].as_u64(),
        "warnings":metrics["warning_count"].as_u64(),
        "tests_failed":metrics["tests_failed"].as_u64(),
        "tests_passed":metrics["tests_passed"].as_u64(),
        "source_changes":report["changes"].as_array().map(Vec::len),
        "truncated":report["truncated"].as_bool()
    })
}

fn question(text: &str, local: bool) -> Result<Value, Error> {
    let q = text.trim();
    let lower = q.to_lowercase();
    if q.is_empty()
        || q.len() > 1024
        || !q
            .chars()
            .all(|c| c.is_alphanumeric() || " ?!,-.+".contains(c))
        || q.split_whitespace().any(|w| {
            w.chars().count() > 40
                || (w.is_ascii() && w.len() >= 24)
                || w.bytes().filter(u8::is_ascii_digit).count() > 10
                || w.contains("..")
                || w.trim_end_matches('.')
                    .split_once('.')
                    .is_some_and(|(_, s)| s.starts_with(char::is_alphabetic))
        })
        || [
            "token",
            "password",
            "secret",
            "apikey",
            "api key",
            "api-key",
            "bearer",
            "private key",
            "authorization",
            "credential",
            "sk-",
            "ghp",
            "парол",
            "секрет",
            "токен",
        ]
        .iter()
        .any(|s| lower.contains(s))
        || lower.split_whitespace().any(|w| w.starts_with("ключ"))
    {
        return Err(REJECTED);
    }
    if local {
        return Ok(Value::String(q.to_owned()));
    }
    // Unknown words might be secrets or code. No user text leaves the machine.
    let topics: Vec<&str> = [
        ("fix", "fix"),
        ("исправ", "fix"),
        ("test", "test"),
        ("тест", "test"),
        ("провер", "verify"),
        ("verify", "verify"),
        ("compare", "compare"),
        ("сравн", "compare"),
        ("warning", "warning"),
        ("предупреж", "warning"),
        ("cmake", "CMake"),
        ("clang", "Clang"),
        ("msvc", "MSVC"),
        ("unreal", "Unreal"),
        ("linux", "Linux"),
        ("windows", "Windows"),
        ("unity", "Unity"),
        ("release", "Release"),
        ("debug", "Debug"),
        ("lode", "Lode"),
        ("git", "Git"),
    ]
    .into_iter()
    .filter(|(word, _)| lower.contains(word))
    .map(|(_, topic)| topic)
    .collect();
    let language = if lower.chars().any(|c| ('а'..='я').contains(&c)) {
        "Russian"
    } else {
        "English"
    };
    Ok(json!({"topics":topics, "reply_language":language}))
}

pub(super) fn request(
    config: &Config,
    report: &Value,
    text: &str,
    yaml: bool,
) -> Result<Vec<u8>, Error> {
    let q = question(text, config.provider == Provider::Local)?;
    let data = json!({"question":q,"facts":facts(report)});
    let body = json!({
        "model":config.model,
        "stream":false,
        "max_tokens":config.max_tokens,
        "messages":[
            {"role":"system","content": if yaml {GENERATE} else {EXPLAIN}},
            {"role":"user","content":data.to_string()}
        ]
    });
    Ok(body.to_string().into_bytes())
}

/// This is still an untrusted draft. The project handler validates it against
/// the locally managed project and requires a separate explicit confirmation.
pub(super) fn proposal(text: &str) -> Option<String> {
    let yaml = if let Some(fenced) = text.strip_prefix("```") {
        let (lang, body) = fenced.split_once('\n')?;
        if !matches!(lang.trim(), "" | "yml" | "yaml") {
            return None;
        }
        body.trim_end().strip_suffix("```")?.trim()
    } else {
        text
    };
    let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(yaml).ok()?;
    let fields = doc.as_mapping()?;
    let jobs = doc.get("jobs")?.as_mapping()?;
    if fields.len() != 2
        || doc.get("version")?.as_u64()? != 1
        || jobs.is_empty()
        || jobs
            .values()
            .any(|j| j.get("publish").is_some() || j.get("command").is_none())
    {
        return None;
    }
    Some(yaml.to_owned())
}
