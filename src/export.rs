//! Safe local destinations for shared-core transcript exports.

use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use anyhow::Context;
use anyhow::Result;
use identity::OperationTarget;
use runtime::export::ReasoningInclusion;
use runtime::ExportOutcome;
use runtime::ServerHandle;
use tempfile::NamedTempFile;

/// How long an export may wait on the server before it is given up
/// locally. The server-side export is not cancelled by this bound,
/// but its staging directory is dropped when this returns, so a
/// late server-side write lands in a deleted staging directory and
/// never reaches the destination. Whether the server accepted the
/// export at all is uncertain, so a timeout is reported as such.
const EXPORT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// The uncertain-outcome wording for an export that outlived its bound.
fn export_timeout_message(timeout: std::time::Duration) -> String {
    format!(
        "transcript export timed out after {}s; the outcome is uncertain because the server may still be working on the export, but its staging copy is discarded when we stop waiting; check the destination before retrying",
        timeout.as_secs()
    )
}

/// Exports the captured session to a local path without replacing an existing
/// destination, including when another process creates it during the export.
pub(crate) async fn export(
    handle: ServerHandle,
    target: OperationTarget,
    destination: PathBuf,
) -> Result<usize> {
    let session = target.session().clone();
    anyhow::ensure!(
        handle.server() == session.server(),
        "export target belongs to a different server"
    );
    let file_name = destination
        .file_name()
        .context("export destination must include a file name")?;
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    if destination_exists(&destination)? {
        anyhow::bail!(
            "export destination already exists: {}",
            destination.display()
        );
    }

    let format = runtime::export::ExportFormat::from_path(&destination);
    let core_directory = tempfile::Builder::new()
        .prefix(".margarita-export-")
        .tempdir_in(parent)
        .with_context(|| format!("create staging directory in {}", parent.display()))?;
    let core_destination = core_directory.path().join(file_name);

    let staging = NamedTempFile::new_in(parent)
        .with_context(|| format!("create staging file in {}", parent.display()))?;
    let outcome = match tokio::time::timeout(
        EXPORT_TIMEOUT,
        handle.export_session(
            target,
            core_destination.clone(),
            format,
            ReasoningInclusion::Omit,
        ),
    )
    .await
    {
        Ok(result) => result.context("request transcript export from the server")?,
        Err(_) => anyhow::bail!(export_timeout_message(EXPORT_TIMEOUT)),
    };
    let messages = match outcome {
        ExportOutcome::Exported { messages, .. } => messages,
        ExportOutcome::Failed { reason } => {
            anyhow::bail!("transcript export failed: {reason}")
        }
    };

    // The copy and fsync run on a blocking thread, not a Tokio worker:
    // a large transcript copy would otherwise stall everything scheduled
    // on that worker between awaits.
    let mut staging = staging;
    tokio::task::spawn_blocking(move || {
        let mut source = fs::File::open(&core_destination)
            .with_context(|| format!("open completed export for {session}"))?;
        io::copy(&mut source, staging.as_file_mut())
            .context("copy completed export into the destination staging file")?;
        staging
            .as_file_mut()
            .sync_all()
            .context("flush completed export to the destination staging file")?;
        staging
            .persist_noclobber(&destination)
            .map_err(|error| error.error)
            .with_context(|| {
                format!("place export without overwriting {}", destination.display())
            })?;
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("join the export copy task")??;

    Ok(messages)
}

fn destination_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::export_timeout_message;

    #[test]
    fn an_export_timeout_is_reported_as_uncertain() {
        let message = export_timeout_message(std::time::Duration::from_secs(120));
        assert!(message.contains("120s"), "{message}");
        assert!(message.contains("uncertain"), "{message}");
        assert!(message.contains("staging copy is discarded"), "{message}");
    }
}
