//! Only fixed SteamPipe directives and validated IDs are emitted. Never
//! propagate provider output (including usernames or session data) to CI.
use super::{Config, Delivery};
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};

pub(super) fn vdf(config: &Config, delivery: &Delivery, preview: bool) -> String {
    let target = if preview {
        r#""Preview" "1""#
    } else {
        r#""SetLive" "qa""#
    };
    format!(
        r#""AppBuild"
{{
    "AppID" "{}"
    "Desc" "Smelter {} {}"
    "ContentRoot" "content"
    "BuildOutput" "output"
    {}
    "Depots"
    {{
        "{}"
        {{
            "FileMapping"
            {{
                "LocalPath" "*"
                "DepotPath" "."
                "recursive" "1"
            }}
        }}
    }}
}}
"#,
        config.app_id, delivery.id, delivery.sha256, target, config.depot_id
    )
}

fn build_id(text: &str, app: u32) -> Result<u32> {
    let re = Regex::new(
        r"(?i)successfully\s+finished\s+appid\s+(\d+)\s+build\s*\(\s*buildid\s+(\d+)\s*\)",
    )?;
    let mut replies = re.captures_iter(text);
    let captures = replies.next().context("missing Steam BuildID")?;
    let id = captures[2].parse::<u32>()?;
    ensure!(
        captures[1].parse::<u32>()? == app && id > 0 && replies.next().is_none(),
        "ambiguous Steam result"
    );
    Ok(id)
}

pub(super) enum Transport {
    Upload {
        executable: PathBuf,
        user: String,
        script: PathBuf,
    },
    Restore {
        build: u32,
        key: String,
    },
}

enum Endpoint {
    Steam,
    #[cfg(test)]
    Loopback(std::net::SocketAddr),
}

async fn restore(target: Endpoint, app: u32, build: u32, key: &str) -> Result<u32> {
    const ROUTE: &str = "/ISteamApps/SetAppBuildLive/v2/";
    let url = match target {
        Endpoint::Steam => format!("https://partner.steam-api.com{ROUTE}"),
        #[cfg(test)]
        Endpoint::Loopback(addr) => {
            ensure!(addr.ip().is_loopback(), "expected a local test server");
            format!("http://{addr}{ROUTE}")
        }
    };
    let mut header = reqwest::header::HeaderValue::from_str(key)?;
    header.set_sensitive(true);
    let client = reqwest::Client::builder()
        .https_only(matches!(target, Endpoint::Steam))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(60))
        .build()?;
    let res = client
        .post(url)
        .header("x-webapi-key", header)
        .form(&[
            ("appid", app.to_string()),
            ("buildid", build.to_string()),
            ("betakey", "qa".into()),
        ])
        .send()
        .await?;
    if res.status() != reqwest::StatusCode::OK {
        bail!("Steam requires reconciliation")
    }

    // Reject duplicate fields and contradictory signals. A 200 alone does
    // not prove the branch changed, so leave the operation pending.
    #[derive(serde::Deserialize)]
    struct Reply {
        response: Confirmation,
    }
    #[derive(serde::Deserialize)]
    struct Confirmation {
        result: Option<u32>,
        success: Option<bool>,
    }
    let confirmation = res.json::<Reply>().await?.response;
    ensure!(
        matches!(
            (confirmation.result, confirmation.success),
            (Some(1), None | Some(true)) | (None, Some(true))
        ),
        "Steam did not confirm the branch change"
    );
    Ok(build)
}

fn credential(root: &Path, dir: &Path, file: &str) -> Result<String> {
    let path = dir.join(file);
    let meta = path
        .symlink_metadata()
        .context("missing Steam credential")?;
    ensure!(
        meta.is_file() && meta.len() < 512,
        "invalid Steam credential file"
    );
    let value = fs::read_to_string(path)?.trim().to_owned();
    ensure!(
        !value.is_empty()
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_'),
        "invalid Steam credential"
    );
    for reserved in [
        "publisher.token",
        "admin.token",
        "operator.token",
        "reader.token",
        "ai.token",
    ] {
        for base in [root, dir] {
            let path = base.join(reserved);
            ensure!(
                !path.try_exists()? || fs::read_to_string(path)?.trim() != value,
                "refusing to reuse a server token"
            );
            if root == dir {
                break;
            }
        }
    }
    Ok(value)
}

pub(super) fn restore_key(root: &Path, dir: &Path) -> Result<String> {
    let key = credential(root, dir, "steam-web.token").context(
        "returning to an existing BuildID requires a dedicated Steamworks publisher key",
    )?;
    ensure!(
        key.len() == 32 && key.bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid publisher key"
    );
    Ok(key)
}

pub(super) fn upload_user(root: &Path, dir: &Path) -> Result<String> {
    credential(root, dir, "steam-user.token")
}

pub(super) fn executable_available(executable: &Path) -> bool {
    executable.is_absolute()
        && fs::metadata(executable).is_ok_and(|metadata| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            metadata.is_file()
        })
}

impl Transport {
    pub(super) fn prepare(
        config: &Config,
        root: &Path,
        dir: &Path,
        stage: &Path,
        restore: Option<u32>,
    ) -> Result<Self> {
        if let Some(build) = restore {
            let key = restore_key(root, dir)?;
            return Ok(Self::Restore { build, key });
        }
        let executable = &config.steamcmd;
        ensure!(
            executable_available(executable),
            "SteamCMD must be an absolute path to the dedicated builder"
        );
        let user = upload_user(root, dir)?;
        let script = std::path::absolute(stage.join("app.vdf"))?;
        ensure!(
            !script
                .to_str()
                .context("invalid script path")?
                .contains(['\r', '\n', '"']),
            "invalid script path"
        );
        Ok(Self::Upload {
            executable: executable.clone(),
            user,
            script,
        })
    }

    pub(super) async fn publish(self, config: &Config) -> Result<u32> {
        match self {
            Self::Upload {
                executable,
                user,
                script,
            } => {
                let mut child = Command::new(&executable)
                    .current_dir(executable.parent().context("SteamCMD directory")?)
                    .args([
                        "+@ShutdownOnFailedCommand",
                        "1",
                        "+@NoPromptForPassword",
                        "1",
                        "+login",
                        &user,
                        "+run_app_build",
                    ])
                    .arg(script)
                    .arg("+quit")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .spawn()?;
                let mut stream = child.stdout.take().context("missing Steam output")?;
                let read = async {
                    let mut tail = Vec::new();
                    let mut bytes = [0; 8192];
                    loop {
                        let n = stream.read(&mut bytes).await?;
                        if n == 0 {
                            break;
                        }
                        tail.extend_from_slice(&bytes[..n]);
                        if tail.len() > 256 * 1024 {
                            tail.drain(..128 * 1024);
                        }
                    }
                    ensure!(child.wait().await?.success(), "SteamCMD failed");
                    build_id(&String::from_utf8_lossy(&tail), config.app_id)
                };
                tokio::time::timeout(Duration::from_secs(7200), read).await?
            }
            Self::Restore { build, key } => {
                restore(Endpoint::Steam, config.app_id, build, &key).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_steam_credentials_are_distinct_from_root_and_profile_tokens() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let profile = root.join("targets").join("store");
        fs::create_dir_all(&profile)?;
        let bogus = "0123456789abcdef0123456789abcdef";
        for dir in [root, profile.as_path()] {
            for name in ["steam-user.token", "steam-web.token"] {
                fs::write(dir.join(name), bogus)?;
            }
            for base in [root, dir] {
                for role in [
                    "admin.token",
                    "operator.token",
                    "reader.token",
                    "publisher.token",
                    "ai.token",
                ] {
                    fs::write(base.join(role), format!(" {bogus}\n"))?;
                    for err in [
                        upload_user(root, dir).unwrap_err(),
                        restore_key(root, dir).unwrap_err(),
                    ] {
                        assert!(!format!("{err:#}").contains(bogus));
                        assert!(format!("{err:#}").contains("refusing to reuse"));
                    }
                    fs::write(base.join(role), "distinct_test_role")?;
                }
            }
            assert_eq!(upload_user(root, dir)?, bogus);
            assert_eq!(restore_key(root, dir)?, bogus);
        }
        Ok(())
    }
    #[tokio::test]
    async fn restore_posts_only_the_requested_qa_build_and_requires_confirmation() -> Result<()> {
        use axum::{
            Form, Router,
            http::{HeaderMap, Uri},
            routing::post,
        };
        use std::{
            collections::BTreeMap,
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            },
        };

        const KEY: &str = "0123456789abcdef0123456789abcdef";
        const REPLIES: [&str; 6] = [
            r#"{"response":{"result":1}}"#,
            r#"{"response":{"success":true}}"#,
            r#"{"response":{}}"#,
            r#"{"response":{"result":1,"success":false}}"#,
            r#"{"response":{"result":2,"success":true}}"#,
            r#"{"response":{"result":2,"result":1}}"#,
        ];
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let handler =
            move |uri: Uri, headers: HeaderMap, Form(form): Form<BTreeMap<String, String>>| {
                let calls = calls.clone();
                async move {
                    assert!(uri.query().is_none());
                    assert_eq!(headers["x-webapi-key"], KEY);
                    assert_eq!(
                        form,
                        BTreeMap::from([
                            ("appid".into(), "432".into()),
                            ("buildid".into(), "872".into()),
                            ("betakey".into(), "qa".into())
                        ])
                    );
                    REPLIES[calls.fetch_add(1, Ordering::SeqCst)]
                }
            };
        let router = Router::new().route("/ISteamApps/SetAppBuildLive/v2/", post(handler));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        for i in 0..REPLIES.len() {
            let response = restore(Endpoint::Loopback(addr), 432, 872, KEY).await;
            if i < 2 {
                assert_eq!(response?, 872);
            } else {
                assert!(response.is_err());
            }
            assert_eq!(count.load(Ordering::SeqCst), i + 1);
        }
        task.abort();
        let _ = task.await;
        Ok(())
    }

    #[test]
    fn only_a_single_matching_app_confirmation_counts() {
        let good = "Success! Successfully finished AppID 432 build (BuildID 872).";
        assert_eq!(build_id(good, 432).unwrap(), 872);
        for bad in [
            "BuildID 872",
            "Build failed",
            "Successfully finished AppID 432 build (BuildID 0)",
        ] {
            assert!(build_id(bad, 432).is_err());
        }
        assert!(build_id(good, 433).is_err());
        assert!(build_id(&good.repeat(2), 432).is_err());
    }
}
