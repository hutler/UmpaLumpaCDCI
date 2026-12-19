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
    pub endpoint: String,
    pub credentials: Registered,
    pub tls: Arc<ClientConfig>,
    pub transfers: Arc<Transfers>,
}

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
        let identity: Identity = if path.try_exists()? {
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
