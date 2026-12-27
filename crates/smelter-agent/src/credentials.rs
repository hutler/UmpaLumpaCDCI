use crate::Options;
use anyhow::{Context, Result, ensure};
use reqwest::Url;
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, pem::PemObject},
};
use serde::{Deserialize, Serialize};
use smelter_protocol::{Register, Registered};
use std::{fs, io::Write, sync::Arc, time::Duration};

#[derive(Serialize, Deserialize)]
struct Identity {
    server: String,
    #[serde(flatten)]
    credentials: Registered,
}

pub struct Agent {
    pub managed: Option<Signer>,
    pub endpoint: String,
    pub credentials: Registered,
    pub tls: Arc<ClientConfig>,
    pub transfers: Arc<Transfers>,
}

#[derive(Clone)]
pub struct Transfers {
    pub client: reqwest::Client,
    pub server: String,
    pub token: String,
}

impl Agent {
    pub async fn load(options: &Options) -> Result<Self> {
        let url = Url::parse(&options.server)?;
        ensure!(
            url.scheme() == "https"
                && url.as_str() == format!("{}/", url.origin().ascii_serialization()),
            "--server must be an HTTPS origin without credentials, path, query or fragment"
        );
        let server = url.origin().ascii_serialization();
        let pem =
            fs::read(options.ca.as_ref().context("missing --ca")?).context("reading --ca file")?;
        let mut roots = RootCertStore::empty();
        for cert in CertificateDer::pem_slice_iter(&pem) {
            roots.add(cert?)?;
        }
        ensure!(!roots.is_empty(), "empty certificate file");
        #[expect(
            deprecated,
            reason = "Use ring on both peers for portable Windows builds"
        )]
        let provider = rustls::crypto::ring::default_provider();
        let tls = ClientConfig::builder_with_provider(provider.into())
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();

        let client = reqwest::Client::builder()
            .use_preconfigured_tls(tls.clone())
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(120))
            .build()?;
        let path = options.data_dir.join("agent.json");
        let mut managed = None;
        let identity: Identity = if options.managed {
            ensure!(
                !path.try_exists()?,
                "managed agents require an independent private directory"
            );
            let file = options
                .token_file
                .as_ref()
                .context("missing managed session")?;
            let session: serde_json::Value = serde_json::from_slice(&fs::read(file)?)?;
            let credentials: Registered = serde_json::from_value(session.clone())?;
            let key = options
                .worker_key
                .as_ref()
                .context("missing --worker-key")?;
            for path in [key, file] {
                ensure!(
                    !path
                        .canonicalize()?
                        .starts_with(options.data_dir.canonicalize()?),
                    "keep worker credentials outside the data directory"
                );
            }
            let isolation = if options.isolation_image.is_some() {
                "isolated"
            } else {
                "trusted"
            };
            managed = Some(Signer::new(
                &fs::read(key)?,
                session["scope"].clone(),
                isolation,
            )?);
            ensure!(
                !credentials.agent_id.is_empty() && credentials.token.len() >= 32,
                "bad managed session"
            );
            Identity {
                server,
                credentials,
            }
        } else if path.try_exists()? {
            let stored: Identity = serde_json::from_slice(&fs::read(path)?)?;
            ensure!(
                stored.server == server,
                "agent is enrolled with another server"
            );
            stored
        } else {
            let file = options
                .token_file
                .as_ref()
                .context("first startup requires --token-file")?;
            let token = fs::read_to_string(file)?.trim().to_owned();
            ensure!(!token.is_empty(), "empty registration token");
            let credentials = client
                .post(format!("{server}/api/v1/register"))
                .timeout(Duration::from_secs(15))
                .json(&Register { token })
                .send()
                .await?
                .error_for_status()?
                .json::<Registered>()
                .await?;
            let identity = Identity {
                server,
                credentials,
            };
            let mut cfg = fs::OpenOptions::new();
            cfg.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                cfg.mode(0o600);
            }
            let mut file = cfg.open(path).context("saving agent identity")?;
            file.write_all(&serde_json::to_vec(&identity)?)?;
            file.sync_all()?;
            identity
        };
        Ok(Self {
            managed,
            transfers: Arc::new(Transfers {
                client,
                server: identity.server.clone(),
                token: identity.credentials.token.clone(),
            }),
            endpoint: format!(
                "wss://{}/api/v1/agent",
                &identity.server["https://".len()..]
            ),
            credentials: identity.credentials,
            tls: Arc::new(tls),
        })
    }
}

pub struct Signer {
    key: ring::signature::Ed25519KeyPair,
    scope: serde_json::Value,
}
impl Signer {
    fn new(raw: &[u8], scope: serde_json::Value, isolation: &str) -> Result<Self> {
        use ring::signature::KeyPair;
        let key = ring::signature::Ed25519KeyPair::from_pkcs8_maybe_unchecked(raw)
            .map_err(|_| anyhow::anyhow!("invalid worker key"))?;
        let public = key
            .public_key()
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        ensure!(
            scope["public_key"] == public && scope["isolation"] == isolation,
            "worker key or isolation mismatch"
        );
        Ok(Self { key, scope })
    }
    // Sign only the two exact M07 operations pinned in the private enrollment.
    pub fn proof(&self, raw: &str) -> Result<Vec<u8>> {
        ensure!(raw.len() <= 16384, "oversized worker request");
        let p: serde_json::Value = serde_json::from_str(raw)?;
        let name = match p["operation"].as_str() {
            Some("worker.claim") => "claim",
            Some("worker.submit") => "submit",
            _ => anyhow::bail!("unexpected operation"),
        };
        let request = p["request_id"].as_str().context("request id")?;
        ensure!(
            request.len() == 36
                && request.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
                && matches!(p["action"].as_str(), Some("reserve" | "continue")),
            "worker proof"
        );
        let s = &self.scope;
        ensure!(
            p == serde_json::json!({
              "installation":s["installation"],"project_id":s["project_id"],"object_type":"project",
              "object_id":s["object_id"],"executor_id":s["executor_id"],"version":s["version"],
              "operation":p["operation"],"params":{"isolation":s["isolation"]},"public_key":s["public_key"],
              "grant_id":s[name]["grant_id"],"generation":s[name]["generation"],"request_id":request,
              "action":p["action"]
            }),
            "worker proof mismatch"
        );
        let bytes = [b"PSina/machine/v1\0".as_slice(), raw.as_bytes()].concat();
        Ok(self.key.sign(&bytes).as_ref().to_vec())
    }
}
