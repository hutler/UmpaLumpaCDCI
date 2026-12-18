//! Small, bounded custom-engine wire format. No tool invocation or source paths.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Build {
    version: u8,
    pub package: String,
    pub sha256: String,
    engine: String,
    compiler: String,
    sdk: String,
    pub os: String,
    pub cpu: String,
    pub gpu: String,
    pub driver: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Scene {
    scene: String,
    camera: String,
    time_ms: u64,
    seed: u64,
    settings: String,
    pub warmup: u32,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Status {
    Passed,
    Failed,
    Crash,
    Timeout,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Outcome {
    pub status: Status,
    pub max_bytes: Option<u64>,
    pub max_frame_ms: Option<f64>,
    pub max_diff: Option<f64>,
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "lowercase", deny_unknown_fields)]
enum Event {
    Build(Build),
    Scene(Scene),
    Frame { ms: f64 },
    Result(Outcome),
}

pub(super) struct Game {
    pub build: Build,
    pub scene: Scene,
    pub result: Outcome,
    pub samples: usize,
    pub median: Option<f64>,
}

fn present(field: &str) -> bool {
    !field.trim().is_empty() && field.len() <= 512 && !field.chars().any(char::is_control)
}
fn hardware(value: &str) -> bool {
    let label = value.trim().to_ascii_lowercase();
    !matches!(
        label.as_str(),
        "unknown" | "n/a" | "none" | "unavailable" | "-" | "cpu" | "0"
    ) && ![
        "software",
        "llvmpipe",
        "warp",
        "swiftshader",
        "basic render",
    ]
    .iter()
    .any(|name| label.contains(name))
}
impl Game {
    pub fn timed(&self) -> bool {
        self.scene.warmup >= 1
            && self.samples >= 3
            && [
                &self.build.cpu,
                &self.build.os,
                &self.build.gpu,
                &self.build.driver,
            ]
            .iter()
            .all(|s| hardware(s))
    }

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut events = std::str::from_utf8(bytes)?
            .lines()
            .map(|line| -> Result<Event> {
                ensure!(
                    line.len() <= 8192 && line.trim_start().starts_with('{'),
                    "invalid event line"
                );
                Ok(serde_json::from_str(line)?)
            });
        let Some(Event::Build(build)) = events.next().transpose()? else {
            bail!("expected build")
        };
        let Some(Event::Scene(scene)) = events.next().transpose()? else {
            bail!("expected scene")
        };
        ensure!(
            build.version == 1
                && build.sha256.len() == 64
                && build.sha256.bytes().all(|b| b.is_ascii_hexdigit())
                && !matches!(
                    build.package.as_str(),
                    "screen.png" | "game.jsonl" | "junit.xml" | "crash.dmp"
                ),
            "invalid build"
        );
        ensure!(
            [
                &build.package,
                &build.engine,
                &build.compiler,
                &build.sdk,
                &build.os,
                &build.cpu,
                &build.gpu,
                &build.driver,
                &scene.scene,
                &scene.camera,
                &scene.settings
            ]
            .iter()
            .all(|value| present(value))
                && scene.warmup <= 1_000_000,
            "invalid metadata"
        );
        let mut frames = Vec::new();
        let mut result = None;
        for event in events {
            ensure!(result.is_none(), "trailing event");
            match event? {
                Event::Frame { ms } => {
                    ensure!(
                        frames.len() < 65_536 && ms > 0. && ms <= 86_400_000.,
                        "invalid frame"
                    );
                    frames.push(ms);
                }
                Event::Result(outcome) => result = Some(outcome),
                _ => bail!("unexpected event"),
            }
        }
        let result = result.context("missing result")?;
        ensure!(
            result.max_frame_ms.is_none_or(|v| v > 0.)
                && result.max_diff.is_none_or(|v| (0.0..=1.0).contains(&v)),
            "invalid budget"
        );
        let samples = frames.len();
        frames.sort_unstable_by(f64::total_cmp);
        let median = (samples > 0).then(|| (frames[samples / 2] + frames[(samples - 1) / 2]) / 2.);
        Ok(Self {
            build,
            scene,
            result,
            samples,
            median,
        })
    }
}

#[derive(Default, Serialize)]
pub(super) struct Junit {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub failures: Vec<String>,
    #[serde(skip)]
    errors: usize,
}

impl Junit {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let xml = roxmltree::Document::parse_with_options(
            std::str::from_utf8(bytes)?,
            roxmltree::ParsingOptions {
                nodes_limit: 50_000,
                allow_dtd: false,
                ..Default::default()
            },
        )?;
        let root = xml.root_element();
        let mut results = Self::default();
        ensure!(
            matches!(root.tag_name().name(), "testsuite" | "testsuites"),
            "expected JUnit root"
        );
        results.suite(root, 0)?;
        ensure!(
            results.passed + results.failed + results.skipped > 0,
            "empty JUnit"
        );
        Ok(results)
    }

    fn suite(&mut self, node: roxmltree::Node<'_, '_>, depth: usize) -> Result<()> {
        ensure!(depth <= 16, "JUnit too deep");
        let before = (self.passed, self.failed, self.skipped);
        let errors_before = self.errors;
        for child in node.children().filter(|n| n.is_element()) {
            match child.tag_name().name() {
                "testsuite" => self.suite(child, depth + 1)?,
                "properties" | "system-out" | "system-err" => {}
                "testcase" if node.has_tag_name("testsuite") => {
                    let name = child
                        .attribute("name")
                        .filter(|s| present(s))
                        .context("missing testcase name")?;
                    let mut state = None;
                    for detail in child.children().filter(|n| n.is_element()) {
                        match detail.tag_name().name() {
                            "failure" | "error" | "skipped" => {
                                ensure!(state.is_none(), "conflicting case results");
                                if detail.has_tag_name("error") {
                                    self.errors += 1;
                                }
                                state = Some(detail);
                            }
                            "properties" | "system-out" | "system-err" => {}
                            _ => bail!("unknown JUnit testcase element"),
                        }
                    }
                    match state {
                        None => self.passed += 1,
                        Some(n) if n.has_tag_name("skipped") => self.skipped += 1,
                        Some(n) => {
                            self.failed += 1;
                            if self.failures.len() < 64 {
                                let message = n
                                    .attribute("message")
                                    .or_else(|| n.text())
                                    .unwrap_or_default();
                                self.failures.push(format!(
                                    "{name}: {}",
                                    message.chars().take(256).collect::<String>()
                                ));
                            }
                        }
                    }
                }
                _ => bail!("unknown JUnit element"),
            }
        }
        let failed = self.failed - before.1;
        let skipped = self.skipped - before.2;
        let count = self.passed - before.0 + failed + skipped;
        let errors = self.errors - errors_before;
        for (attr, total) in [
            ("tests", count),
            ("skipped", skipped),
            ("errors", errors),
            ("failures", failed - errors),
        ] {
            if let Some(value) = node.attribute(attr) {
                ensure!(
                    value.parse::<usize>()? == total,
                    "inconsistent JUnit counters"
                );
            }
        }
        Ok(())
    }
}
