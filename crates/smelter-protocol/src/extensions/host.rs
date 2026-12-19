use super::*;
use std::{collections::BTreeMap, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    time::timeout,
};
use uuid::Uuid;

type Files = BTreeMap<String, String>;
const READY: Duration = Duration::from_secs(5);

pub struct Session {
    child: Child,
    _work: tempfile::TempDir,
    request: String,
    action: String,
    received: usize,
}
// On Windows the worker holds its current directory open until termination.
// Cancellation drops this future, so do not rely on an async epilogue for cleanup.
impl Drop for Session {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.start_kill();
            #[cfg(windows)]
            for _ in 0..50 {
                if !matches!(self.child.try_wait(), Ok(None)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

impl Session {
    pub async fn open(data: &Path, pin: &Identity, action: &str) -> Result<Self> {
        let pkg = package(data, pin, action)?;
        Self::start(&pkg, action).await
    }
    async fn start(pkg: &Package, action: &str) -> Result<Self> {
        ensure!(
            cfg!(any(windows, target_os = "linux")),
            "unsupported extension runtime"
        );
        let work = tempfile::Builder::new()
            .prefix("smelter-extension-")
            .tempdir()?;
        let child = Command::new(std::env::current_exe()?)
            .arg("--smelter-extension-worker")
            .env_clear()
            .current_dir(work.path())
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("extension runtime unavailable")?;
        let mut s = Self {
            child,
            _work: work,
            request: Uuid::new_v4().to_string(),
            action: action.to_owned(),
            received: 0,
        };
        let required = if action == "prepare" {
            vec![action, "publish"]
        } else {
            vec![action]
        };
        let hello = json!({"type":"hello","wire":[1],"required":required,"request":s.request});
        validate(&hello)?;
        let expected = json!({
            "type":"ready", "wire":1, "request":s.request,
            "identity":pkg.manifest.identity, "supports":pkg.manifest.actions
        });
        timeout(READY, async {
            s.send(&json!(pkg), worker::BOOT_MAX).await?;
            s.send(&hello, FRAME).await?;
            ensure!(s.recv().await? == expected, "extension handshake mismatch");
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("extension handshake timeout")??;
        Ok(s)
    }
    async fn send(&mut self, v: &Value, limit: usize) -> Result<()> {
        let bytes = serde_json::to_vec(v)?;
        ensure!(bytes.len() <= limit, "extension frame too large");
        let stdin = self
            .child
            .stdin
            .as_mut()
            .context("extension input closed")?;
        stdin.write_u32(bytes.len() as u32).await?;
        stdin.write_all(&bytes).await?;
        Ok(())
    }
    async fn recv(&mut self) -> Result<Value> {
        let stdout = self
            .child
            .stdout
            .as_mut()
            .context("extension output closed")?;
        let n = stdout
            .read_u32()
            .await
            .context("extension stopped before reply")? as usize;
        ensure!((1..=FRAME).contains(&n), "invalid extension frame length");
        self.received += 4 + n;
        ensure!(self.received <= 1024 * 1024, "extension output limit");
        let mut bytes = vec![0; n];
        stdout.read_exact(&mut bytes).await?;
        serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid extension reply"))
    }
    async fn finish(&mut self) -> Result<()> {
        drop(self.child.stdin.take());
        let mut b = [0u8];
        ensure!(
            self.child.stdout.as_mut().unwrap().read(&mut b).await? == 0,
            "trailing extension data"
        );
        ensure!(
            self.child.wait().await?.success(),
            "extension process failed"
        );
        Ok(())
    }
    pub async fn execute(self, input: Value, resources: Value, budget: Duration) -> Result<Value> {
        Ok(self.run(input, resources, budget).await?.0)
    }
    async fn run(
        mut self,
        input: Value,
        resources: Value,
        budget: Duration,
    ) -> Result<(Value, Files)> {
        let ms = u64::try_from(budget.as_millis())?;
        let frame = json!({"type":"execute","request":self.request,"action":self.action,"input":input,"timeout_ms":ms});
        validate(&frame)?;
        ensure!(
            self.action != "prepare" || frame["input"]["intent"] == "publish",
            "unsupported delivery intent"
        );
        let result = timeout(budget, self.exchange(frame, resources)).await;
        match result {
            Ok(value) => value,
            Err(_) => {
                let _ = self.child.kill().await;
                anyhow::bail!("extension timeout")
            }
        }
    }

    async fn exchange(&mut self, frame: Value, resources: Value) -> Result<(Value, Files)> {
        self.send(&frame, FRAME).await?;
        self.send(&resources, FRAME).await?;
        let mut percent = 0;
        let mut progress = 0;
        let mut reply = loop {
            let msg = self.recv().await?;
            validate(&msg)?;
            ensure!(msg["request"] == self.request, "wrong extension session");
            if msg["type"] != "progress" {
                break msg;
            }
            progress += 1;
            let next = msg["percent"].as_u64().context("invalid progress")?;
            ensure!(
                next >= percent && progress <= 1024,
                "invalid extension progress"
            );
            percent = next;
        };
        ensure!(
            reply["type"] == "result" && reply["action"] == self.action,
            "extension action failed"
        );
        let files: Files = if self.action == "run" {
            serde_json::from_value(self.recv().await?)
                .map_err(|_| anyhow::anyhow!("invalid step outputs"))?
        } else {
            Files::new()
        };
        self.finish().await?;
        let output = reply["output"].take();
        if self.action == "run" {
            let expected = files
                .iter()
                .map(|(name, data)| json!({"name":name,"sha256":digest(data),"bytes":data.len()}))
                .collect::<Vec<_>>();
            ensure!(output["outputs"] == json!(expected), "step output mismatch");
        }
        Ok((output, files))
    }
}
pub(super) async fn probe(pkg: &Package) -> Result<()> {
    let mut session = Session::start(pkg, &pkg.manifest.actions[0]).await?;
    timeout(Duration::from_secs(2), async {
        let cancel = json!({"type":"cancel","request":session.request,"reason":"operator"});
        session.send(&cancel, FRAME).await?;
        let reply = session.recv().await?;
        ensure!(
            reply == json!({"type":"error","request":session.request,"code":"cancelled"}),
            "invalid extension cancellation"
        );
        session.finish().await
    })
    .await
    .context("extension cancellation timeout")?
}
pub async fn invoke(
    data: &Path,
    pin: &Identity,
    action: &str,
    input: Value,
    resources: Value,
    budget: Duration,
) -> Result<Value> {
    Session::open(data, pin, action)
        .await?
        .execute(input, resources, budget)
        .await
}
pub async fn invoke_step(
    data: &Path,
    pin: &Identity,
    action: &str,
    input: Value,
    resources: Value,
    budget: Duration,
) -> Result<(Value, Files)> {
    ensure!(action == "run" && pin.kind == "step", "expected step");
    Session::open(data, pin, action)
        .await?
        .run(input, resources, budget)
        .await
}
pub fn invoke_blocking(
    data: &Path,
    pin: &Identity,
    action: &str,
    input: Value,
    resources: Value,
    budget: Duration,
) -> Result<Value> {
    std::thread::scope(|s| {
        s.spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(invoke(data, pin, action, input, resources, budget))
        })
        .join()
        .map_err(|_| anyhow::anyhow!("extension runtime failed"))?
    })
}
