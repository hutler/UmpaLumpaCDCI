//! Offline installer. The launcher isn't supplied by an update. It verifies
//! the public key pinned at bootstrap and activates immutable revision slots.
use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use smelter_protocol::WIRE_VERSION;
use std::{
    collections::BTreeMap,
    env, fs,
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

const MANIFEST: &str = "release.json";
const SIGNATURE: &str = "release.sig";
const STATE: &str = "installation.json";

#[derive(Parser)]
#[command(
    name = "smelter-setup",
    version,
    about = "Install or switch a signed Smelter release"
)]
struct Options {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Create a new private installation directory. Verify the setup program first.
    Install {
        root: PathBuf,
        #[arg(long)]
        component: Component,
        /// Trusted Ed25519 public key (64 hex digits), obtained separately.
        #[arg(long)]
        key: String,
        #[arg(long, default_value = ".")]
        package: PathBuf,
    },
    /// Activate a newer signed release while the installed process is stopped.
    Update {
        root: PathBuf,
        #[arg(long)]
        package: PathBuf,
    },
    /// Recheck and reactivate the previous binaries without changing user data.
    Rollback { root: PathBuf },
    /// Print the verified executable path. Pass --data-dir ROOT/data when starting it.
    Path {
        root: PathBuf,
        #[arg(long)]
        game: bool,
    },
}

#[derive(Clone, Copy, Deserialize, Serialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Component {
    Server,
    Agent,
    Publisher,
}

impl Component {
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Server | Self::Publisher => &["smelter"],
            Self::Agent => &["smelter-agent", "smelter-game"],
        }
    }

    fn lock(self) -> &'static str {
        match self {
            Self::Server => "server.lock",
            Self::Agent => "agent.lock",
            Self::Publisher => "publisher.lock",
        }
    }
}

fn binary(name: &str) -> String {
    format!("{name}{}", env::consts::EXE_SUFFIX)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: u32,
    protocol: String,
    platform: String,
    version: [u32; 3],
    build: u64,
    schema: u32,
    files: BTreeMap<String, String>,
}

struct Release {
    manifest: Manifest,
    signed: Vec<u8>,
    signature: Vec<u8>,
}

fn read_regular(path: &Path, max: u64) -> Result<Vec<u8>> {
    let metadata = path.symlink_metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= max,
        "expected regular file within size limit"
    );
    Ok(fs::read(path)?)
}

fn public_key(key: &str) -> Result<[u8; 32]> {
    ensure!(key.len() == 64 && key.is_ascii(), "invalid public key");
    let mut bytes = [0; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&key[i * 2..i * 2 + 2], 16)?;
    }
    Ok(bytes)
}

impl Release {
    fn read(path: &Path, key: &str) -> Result<Self> {
        let signed = read_regular(&path.join(MANIFEST), 16 * 1024)?;
        let signature = read_regular(&path.join(SIGNATURE), 64)?;
        UnparsedPublicKey::new(&ED25519, public_key(key)?)
            .verify(&signed, &signature)
            .map_err(|_| anyhow::anyhow!("invalid release signature"))?;
        let manifest: Manifest = serde_json::from_slice(&signed)?;
        ensure!(manifest.format == 1, "unsupported manifest format");
        ensure!(manifest.protocol == WIRE_VERSION, "incompatible protocol");
        ensure!(
            manifest.platform == format!("{}-{}", env::consts::OS, env::consts::ARCH),
            "incompatible platform"
        );
        Ok(Self {
            manifest,
            signed,
            signature,
        })
    }

    fn id(&self) -> String {
        format!("{:x}", Sha256::digest(&self.signed))
    }

    fn verify(&self, dir: &Path, name: &str) -> Result<()> {
        let name = binary(name);
        let path = dir.join(&name);
        ensure!(path.symlink_metadata()?.is_file(), "not a regular binary");
        let mut digest = Sha256::new();
        io::copy(&mut File::open(path)?, &mut digest)?;
        let hash = format!("{:x}", digest.finalize());
        ensure!(
            self.manifest.files.get(&name) == Some(&hash),
            "digest mismatch for {name}"
        );
        Ok(())
    }

    // Only copy fixed names, without inheriting links, ACLs or executable flags.
    fn stage_binary(&self, source: &Path, dest: &Path, name: &str) -> Result<()> {
        let file = binary(name);
        let src = source.join(&file);
        ensure!(src.symlink_metadata()?.is_file(), "expected binary");
        let mut out = File::create_new(dest.join(file))?;
        io::copy(&mut File::open(src)?, &mut out)?;
        out.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            out.set_permissions(fs::Permissions::from_mode(0o755))?;
        }
        drop(out);
        self.verify(dest, name)
    }

    fn stage(&self, source: &Path, root: &Path, component: Component) -> Result<()> {
        let stage = tempfile::tempdir_in(root)?;
        for name in component.names() {
            self.stage_binary(source, stage.path(), name)?;
        }
        fs::write(stage.path().join(MANIFEST), &self.signed)?;
        fs::write(stage.path().join(SIGNATURE), &self.signature)?;
        let target = root.join(self.id());
        if target.try_exists()? {
            // Resume after an interruption between placing the files and
            // replacing the state. Never overwrite an installed revision.
            ensure!(
                target.symlink_metadata()?.is_dir(),
                "invalid installation slot"
            );
            ensure!(
                read_regular(&target.join(MANIFEST), 16384)? == self.signed
                    && read_regular(&target.join(SIGNATURE), 64)? == self.signature,
                "slot mismatch"
            );
            for name in component.names() {
                self.verify(&target, name)?;
            }
        } else {
            fs::rename(stage.path(), target)?;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Installation {
    component: Component,
    key: String,
    active: String,
    previous: Option<String>,
    highest: ([u32; 3], u64),
    schema: u32,
}

impl Installation {
    fn read(root: &Path) -> Result<Self> {
        Ok(serde_json::from_slice(&read_regular(
            &root.join(STATE),
            4096,
        )?)?)
    }

    fn save(&self, root: &Path) -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(root)?;
        tmp.write_all(&serde_json::to_vec_pretty(self)?)?;
        tmp.as_file().sync_all()?;
        tmp.persist(root.join(STATE))?;
        Ok(())
    }

    fn verified_slot(&self, root: &Path, id: &str) -> Result<(PathBuf, Manifest)> {
        ensure!(
            id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()),
            "invalid slot"
        );
        let dir = root.join(id);
        ensure!(
            dir.symlink_metadata()?.is_dir(),
            "invalid installation directory"
        );
        let release = Release::read(&dir, &self.key)?;
        ensure!(release.id() == id, "unexpected manifest");
        if self.component == Component::Server {
            ensure!(
                self.schema == release.manifest.schema,
                "incompatible database schema"
            );
        }
        for name in self.component.names() {
            release.verify(&dir, name)?;
        }
        Ok((dir, release.manifest))
    }
}

fn install(root: &Path, component: Component, key: String, package: &Path) -> Result<()> {
    ensure!(!root.try_exists()?, "use a new installation directory");
    let release = Release::read(package, &key)?;
    let parent = root
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stage = tempfile::tempdir_in(parent)?;
    let dir = stage.path();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    // Displaying an installer digest in the release notes also protects
    // the initial installation, before this verifier can be trusted.
    release.stage_binary(package, dir, "smelter-setup")?;
    fs::create_dir(dir.join("data"))?;
    release.stage(package, dir, component)?;
    Installation {
        component,
        key,
        active: release.id(),
        previous: None,
        highest: (release.manifest.version, release.manifest.build),
        schema: release.manifest.schema,
    }
    .save(dir)?;
    fs::rename(dir, root)?;
    Ok(())
}

// The signed schema field is the fresh-install baseline. Starting in 1.3.0
// the same server also reads schema 10 after the first accelerated submission.
// Check the actual data while the service lock is held, before changing slots.
fn check_server(data: &Path, target: &Manifest) -> Result<()> {
    let path = data.join("smelter.db");
    let wal = data.join("smelter.db-wal");
    if !path.try_exists()? && !wal.try_exists()? {
        return Ok(()); // A new installation may not have been started yet.
    }
    let version = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(smelter_db::switchable_schema(&path, &wal))
        .context("cannot verify stopped server database; run doctor before switching")?;
    if version == 10 {
        ensure!(
            target.version >= [1, 3, 0],
            "server schema 10 requires Smelter 1.3.0 or later; keep the current server or restore a verified schema 9 backup into a new directory"
        );
    } else {
        ensure!(
            version <= i64::from(target.schema),
            "incompatible server schema {version}"
        );
    }
    Ok(())
}

fn switch(root: &Path, package: Option<&Path>) -> Result<()> {
    let initial = Installation::read(root)?;
    let data = root.join("data");
    ensure!(data.symlink_metadata()?.is_dir(), "invalid data directory");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(data.join(initial.component.lock()))?;
    lock.try_lock()
        .context("installation in use; wait for running jobs and stop this service")?;
    // Re-read the active slot after serialising with all other maintenance.
    let mut state = Installation::read(root)?;
    ensure!(state.component == initial.component, "installation changed");
    if let Some(package) = package {
        let release = Release::read(package, &state.key)?;
        let version = (release.manifest.version, release.manifest.build);
        ensure!(version > state.highest, "old or replayed release");
        if state.component == Component::Server {
            ensure!(
                state.schema == release.manifest.schema,
                "database schema change needs an offline backup and a fresh installation"
            );
            check_server(&data, &release.manifest)?;
        }
        release.stage(package, root, state.component)?;
        state.highest = version;
        state.previous = Some(state.active);
        state.active = release.id();
    } else {
        let id = state.previous.take().context("no previous release")?;
        let (_, target) = state.verified_slot(root, &id)?;
        if state.component == Component::Server {
            check_server(&data, &target)?;
        }
        state.previous = Some(state.active);
        state.active = id;
    }
    state.save(root)
}

fn main() -> Result<()> {
    match Options::parse().action {
        Action::Install {
            root,
            component,
            key,
            package,
        } => install(&root, component, key, &package),
        Action::Update { root, package } => switch(&root, Some(&package)),
        Action::Rollback { root } => switch(&root, None),
        Action::Path { root, game } => {
            let state = Installation::read(&root)?;
            let (dir, _) = state.verified_slot(&std::path::absolute(root)?, &state.active)?;
            let name = state
                .component
                .names()
                .get(usize::from(game))
                .context("--game is available only for an agent")?;
            println!("{}", dir.join(binary(name)).display());
            Ok(())
        }
    }
}
