//! Parse evidence only. Never follow paths, execute commands or interpret
//! structured output as authorization. All strings originate in the log.
use regex::{Captures, Regex};
use serde::Serialize;
use std::sync::LazyLock;

macro_rules! pattern {
    ($name:ident, $expr:literal) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($expr).unwrap());
    };
}

pattern!(
    ANSI,
    r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\))"
);
pattern!(
    PREFIX,
    r"(?i)^(?:\d+>|\[\d+/\d+\]|\[\d{4}\.[\d.: -]+\]|\[\s*\d+\]|UATHelper: [^:]+:|(?:UnrealBuildTool|AutomationTool|RunUAT|LogInit|LogOutputDevice):)\s*"
);
pattern!(
    MSVC,
    r"(?i)^(?:(?<file>.+?)\((?<line>[0-9]+)(?:,\s*(?<column>[0-9]+))?\)\s*:\s*|(?<origin>[^:]+?)\s*:\s*)?(?<level>fatal error|error|warning|неустранимая ошибка|фатальная ошибка|ошибка|предупреждение)(?:\s+(?<code>[a-z]+[0-9]+))?\s*:\s*(?<msg>.*)$"
);
pattern!(
    CLANG,
    r"(?i)^(?<file>.+?):(?<line>[0-9]+)(?::(?<column>[0-9]+))?:\s*(?<level>fatal error|error|warning):\s*(?<msg>.*)$"
);
pattern!(
    ENGINE,
    r"(?i)^(?:Log[A-Za-z0-9_]+|AutomationTool|UnrealBuildTool):\s*(?<level>fatal error|error|warning):\s*(?<msg>.*)$"
);
pattern!(
    CMAKE,
    r"^CMake (?<level>Error|Warning)(?: \([^)]+\))? (?:at|in) (?<file>.+?)(?::(?<line>[0-9]+))?(?: \([^)]+\))?:\s*(?<msg>.*)$"
);
pattern!(
    ASSET,
    r"^(?:\[AssetLog\]\s*)?(?<file>.+?\.(?:uasset|umap|ush|usf)):\s*(?<msg>.*)$"
);
pattern!(
    ENGINE_FATAL,
    r"(?i)^(?<level>fatal error):\s*\[File:\s*(?<file>[^\]]+)\]\s*\[Line:\s*(?<line>[0-9]+)\]\s*(?<msg>.*)$"
);
pattern!(
    PROJECT_SUFFIX,
    r"(?i)\s+\[[^\[\]]+\.(?:vcxproj|csproj|sln)\]$"
);
pattern!(
    CTEST,
    r"Test\s+#\d+:\s*(?<name>.+?)\s*\.{2,}\s*(?:\*{3})?(?<result>Passed|Failed|Skipped|Not Run|Timeout|Exception)"
);
pattern!(
    RUST_TEST,
    r"^test (?<name>.+?) \.\.\. (?<result>ok|FAILED|ignored)\b"
);
pattern!(
    GTEST,
    r"^\[\s*(?<result>OK|FAILED|SKIPPED)\s*\]\s*(?<name>.+?) \(\d+ ms\)$"
);
pattern!(
    UE_TEST,
    r"Test Completed\. Result=\{(?<result>Success|Fail|Failing|Skipped)\} Name=\{(?<name>[^}]+)\}"
);

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize)]
pub(super) struct Finding {
    tool: &'static str,
    pub severity: &'static str,
    code: Option<String>,
    file: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
    message: String,
}

pub(super) fn clean(raw: &str) -> std::borrow::Cow<'_, str> {
    ANSI.replace_all(raw.trim_start_matches('\u{feff}').trim(), "")
}

fn path(file: &str, attempt: Option<&str>) -> String {
    let path = file.trim().trim_matches('"').replace('\\', "/");
    let path = attempt
        .and_then(|id| path.split_once(&format!("/work/{id}/")).map(|(_, p)| p))
        .unwrap_or(&path);
    path.trim_start_matches("./").replace("/./", "/")
}

fn capture<'a>(c: &Captures<'a>, name: &str) -> Option<&'a str> {
    c.name(name).map(|v| v.as_str())
}

fn finding(tool: &'static str, c: Captures<'_>, attempt: Option<&str>) -> Finding {
    let number = |name| capture(&c, name)?.parse::<u32>().ok().filter(|n| *n > 0);
    Finding {
        tool,
        severity: match c["level"].to_lowercase().as_str() {
            "warning" | "предупреждение" => "warning",
            "fatal error" | "неустранимая ошибка" | "фатальная ошибка" => {
                "fatal"
            }
            _ => "error",
        },
        code: capture(&c, "code").map(str::to_ascii_uppercase),
        file: capture(&c, "file").map(|s| path(s, attempt)),
        line: number("line"),
        column: number("column"),
        message: c["msg"].trim().to_owned(),
    }
}

pub(super) fn diagnostic(raw: &str, attempt: Option<&str>) -> Option<Finding> {
    if !raw.contains(':') {
        return None;
    }
    let mut line = raw.trim();
    let mut unreal = false;
    while let Some(m) = PREFIX.find(line) {
        unreal |= m.as_str().contains(':');
        line = &line[m.end()..];
    }
    let engine = ENGINE.captures(line);
    if let Some(ref c) = engine {
        line = capture(c, "msg")?;
        unreal = true;
    }
    if let Some(c) = ENGINE_FATAL.captures(line) {
        return Some(finding("unreal", c, attempt));
    }
    if let Some(c) = CMAKE.captures(line) {
        return Some(finding("cmake", c, attempt));
    }
    if let Some(c) = CLANG.captures(line) {
        return Some(finding("clang", c, attempt));
    }
    if let Some(c) = MSVC.captures(line) {
        let tool = match (capture(&c, "code"), capture(&c, "origin")) {
            (Some(code), _) if code.starts_with("CS") => "unity",
            (Some(_), _) => "msvc",
            (_, Some(name)) if name.starts_with("clang") || name == "ld.lld" => "clang",
            _ if unreal || line.starts_with("ERROR:") || line.contains("): Error:") => "unreal",
            _ if capture(&c, "file").is_some() => "msvc",
            _ => "compiler",
        };
        let mut record = finding(tool, c, attempt);
        if matches!(tool, "msvc" | "unity") && record.message.ends_with(']') {
            record.message = PROJECT_SUFFIX.replace(&record.message, "").into_owned();
        }
        return Some(record);
    }
    let mut record = finding("unreal", engine?, attempt);
    if let Some(c) = ASSET.captures(line) {
        record.file = Some(path(&c["file"], attempt));
        record.message = c["msg"].to_owned();
    }
    Some(record)
}

pub(super) fn test_result(line: &str) -> Option<(&str, &'static str)> {
    let c = CTEST
        .captures(line)
        .or_else(|| RUST_TEST.captures(line))
        .or_else(|| GTEST.captures(line))
        .or_else(|| UE_TEST.captures(line))?;
    let status = match &c["result"] {
        "ok" | "Passed" | "OK" | "Success" => "passed",
        "ignored" | "Skipped" | "SKIPPED" | "Not Run" => "skipped",
        _ => "failed",
    };
    Some((capture(&c, "name")?.trim(), status))
}
