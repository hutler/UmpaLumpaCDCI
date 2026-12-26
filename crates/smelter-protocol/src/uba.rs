//! The pipeline selects one target. Only the agent supplies UBT options.
use anyhow::{Result, ensure};

pub fn validate_project(argv: &[String], sources: &[crate::Source]) -> Result<()> {
    validate(argv)?;
    let path = argv[4].trim_start_matches("-Project=");
    ensure!(
        sources
            .iter()
            .any(|source| path.starts_with(&format!("{}/", source.path))),
        "UBT project must belong to a trusted source"
    );
    Ok(())
}

pub fn validate(argv: &[String]) -> Result<()> {
    let [tool, target, platform, configuration, project] = argv else {
        anyhow::bail!("expected ubt TARGET Win64 Development -Project=path/to/project.uproject")
    };
    ensure!(
        tool == "ubt"
            && platform == "Win64"
            && configuration == "Development"
            && target.starts_with(|c: char| c.is_ascii_alphabetic())
            && target.len() <= 128
            && target
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_'),
        "expected ubt TARGET Win64 Development"
    );
    let path = project.strip_prefix("-Project=").unwrap_or_default();
    ensure!(
        path.ends_with(".uproject")
            && path.split('/').all(|part| {
                !part.is_empty()
                    && !part.starts_with(['.', '-', ' '])
                    && !part.ends_with(['.', ' '])
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"._- ".contains(&c))
            }),
        "expected a relative -Project=path/to/project.uproject using forward slashes"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipeline_cannot_add_ubt_arguments_or_override_project_location() {
        let mut args = [
            "ubt",
            "Probe",
            "Win64",
            "Development",
            "-Project=src/Probe.uproject",
        ]
        .map(String::from);
        assert!(validate(&args).is_ok());
        for invalid in [
            "../Probe",
            "/Probe",
            "C:/Probe",
            "a\\Probe",
            "x -flag=1",
            "x+Other",
        ] {
            args[4] = format!("-Project={invalid}.uproject");
            assert!(validate(&args).is_err());
        }
        args[4] = "-Project=My Game/Probe.uproject".into();
        let mut extra = args.to_vec();
        extra.push("-UBAForceRemote".into());
        assert!(validate(&extra).is_err());
        args[1] = "-UBAHorde=other".into();
        assert!(validate(&args).is_err());
    }
}
