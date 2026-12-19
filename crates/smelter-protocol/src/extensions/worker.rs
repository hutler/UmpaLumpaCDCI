//! Trusted worker in the installed executable. Guest code runs only in the
//! interpreter, with no native imports, callbacks, network or filesystem.
use super::*;
use rquickjs::{Context as JsContext, Runtime};
use std::io::{stdin, stdout};

pub fn worker_mode() -> bool {
    let mut args = std::env::args_os().skip(1);
    args.next()
        .is_some_and(|s| s == "--smelter-extension-worker")
        && args.next().is_none()
}
fn receive(reader: &mut impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    let n = u32::from_be_bytes(header) as usize;
    ensure!((1..=limit).contains(&n), "invalid input frame");
    let mut bytes = vec![0; n];
    reader.read_exact(&mut bytes)?;
    Ok(bytes)
}
fn send(writer: &mut impl Write, bytes: &[u8]) -> Result<()> {
    ensure!((1..=FRAME).contains(&bytes.len()), "invalid output frame");
    writer.write_all(&(bytes.len() as u32).to_be_bytes())?;
    writer.write_all(bytes)?;
    writer.flush()?;
    Ok(())
}
fn js_value(ctx: &rquickjs::Ctx<'_>, src: &str) -> Result<Value> {
    let result = ctx
        .eval::<String, _>(src)
        .map_err(|_| anyhow::anyhow!("module rejected invocation"))?;
    ensure!(result.len() <= FRAME, "oversized guest result");
    Ok(serde_json::from_str(&result)?)
}
fn step_files(reply: &mut Value) -> Result<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Step {
        exit_code: u8,
        files: std::collections::BTreeMap<String, String>,
    }
    let step: Step = serde_json::from_value(reply["output"].take())?;
    ensure!(step.files.len() <= 16, "too many outputs");
    let outputs: Vec<_> = step
        .files
        .iter()
        .map(|(name, data)| json!({"name":name,"bytes":data.len(),"sha256":digest(data)}))
        .collect();
    reply["output"] = json!({"exit_code":step.exit_code,"outputs":outputs});
    Ok(json!(step.files))
}
pub(super) const BOOT_MAX: usize = 8 * FRAME;
pub fn worker() -> Result<()> {
    let mut reader = stdin().lock();
    let mut writer = stdout().lock();
    let pkg: Package = serde_json::from_slice(&receive(&mut reader, BOOT_MAX)?)?;
    let hello: Value = serde_json::from_slice(&receive(&mut reader, FRAME)?)?;
    let rt = Runtime::new().map_err(|_| anyhow::anyhow!("runtime unavailable"))?;
    rt.set_memory_limit(16 * 1024 * 1024);
    rt.set_max_stack_size(256 * 1024);
    let start = std::time::Instant::now();
    let deadline = std::rc::Rc::new(std::cell::Cell::new(5000_u64));
    let limit = deadline.clone();
    rt.set_interrupt_handler(Some(Box::new(move || {
        start.elapsed().as_millis() >= limit.get() as u128
    })));
    let context = JsContext::full(&rt).map_err(|_| anyhow::anyhow!("runtime unavailable"))?;
    context.with(|ctx| -> Result<()> {
        // Parse JSON as data, never as source. Never forward JS exception text.
        let bind = |name: &str, data: String| {
            ctx.globals().set(name.to_owned(), data)
                .map_err(|_| anyhow::anyhow!("worker input failed"))
        };
        bind("manifestJSON", serde_json::to_string(&pkg.manifest)?)?;
        bind("helloJSON", hello.to_string())?;
        ctx.eval::<(), _>(pkg.module).map_err(|_| anyhow::anyhow!("module failed"))?;
        ctx.eval::<(), _>(include_str!("../../../../sdk/bridge.js"))
            .map_err(|_| anyhow::anyhow!("bridge failed"))?;
        let ready = js_value(&ctx, "const channel = connect(JSON.parse(manifestJSON), JSON.parse(helloJSON)); JSON.stringify(channel.ready)")?;
        send(&mut writer, &serde_json::to_vec(&ready)?)?;
        let frame: Value = serde_json::from_slice(&receive(&mut reader, FRAME)?)?;
        let resources = if frame["type"] == "execute" {
            receive(&mut reader, FRAME)?
        } else {
            b"{}".to_vec()
        };
        let budget = frame["timeout_ms"].as_u64().unwrap_or(2000).min(3600000);
        deadline.set(start.elapsed().as_millis() as u64 + budget);
        bind("frameJSON", frame.to_string())?;
        bind("resourceJSON", String::from_utf8(resources)?)?;
        let mut reply = js_value(&ctx,
            "JSON.stringify(channel.receive(JSON.parse(frameJSON), JSON.parse(resourceJSON)))")
            .unwrap_or_else(|_| json!({"type":"error","request":hello["request"],"code":"internal"}));
        let progress = js_value(&ctx, "JSON.stringify(channel.progress)")?;
        let messages = progress.as_array().context("invalid progress")?;
        ensure!(messages.len() <= 1024, "too many progress frames");
        for msg in messages {
            send(&mut writer, &serde_json::to_vec(msg)?)?;
        }
        let step = frame["action"] == "run" && reply["type"] == "result";
        let files = if step { Some(step_files(&mut reply)?) } else { None };
        send(&mut writer, &serde_json::to_vec(&reply)?)?;
        if let Some(files) = files {
            send(&mut writer, &serde_json::to_vec(&files)?)?;
        }
        Ok(())
    })
}
