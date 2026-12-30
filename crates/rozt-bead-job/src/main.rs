use rozt_bead_job::{Context, Manifest};
use std::{env, fs, path::PathBuf};

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "--payload-schema" {
        println!(
            "{}",
            serde_json::to_string_pretty(&rozt_bead_job::payload_schema()).unwrap()
        );
        return Ok(());
    }
    if args.len() == 2 && args[0] == "--executable-artifact" {
        println!(
            "{}",
            serde_json::to_string_pretty(&rozt_bead_job::executable_artifact(&PathBuf::from(
                &args[1]
            ))?)
            .unwrap()
        );
        return Ok(());
    }
    if !args.is_empty() {
        return Err("usage: rozt-bead-job [--payload-schema | --executable-artifact PATH]; execution uses ROZT_JOB_MANIFEST, ROZT_SOURCE_DATASET_ROOT, ROZT_INPUT_DATASET_ROOT, ROZT_BEAD_EXECUTABLE, JOBMAN_PROGRESS_FILE".into());
    }
    let path = |name: &str| {
        env::var_os(name)
            .map(PathBuf::from)
            .ok_or_else(|| format!("{name} is not set"))
    };
    let manifest_path = path("ROZT_JOB_MANIFEST")?;
    let manifest: Manifest =
        serde_json::from_slice(&fs::read(&manifest_path).map_err(|e| e.to_string())?)
            .map_err(|e| format!("invalid manifest: {e}"))?;
    rozt_bead_job::run(
        &manifest,
        &Context {
            job_directory: manifest_path.parent().ok_or("manifest has no parent")?,
            source_dataset: &path("ROZT_SOURCE_DATASET_ROOT")?,
            staging_overlay: &path("ROZT_INPUT_DATASET_ROOT")?,
            executable: &path("ROZT_BEAD_EXECUTABLE")?,
            progress_file: &path("JOBMAN_PROGRESS_FILE")?,
        },
    )?;
    Ok(())
}
