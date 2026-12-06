//! Non-blocking native OS multi-file attachment picker implementing [`FilePicker`].
//!
//! Spawns the platform's native file chooser off the UI thread (`spawn_blocking`) and
//! terminates it cleanly if the application shuts down while the dialog is open.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use kestrel_core::error::StorageError;
use kestrel_core::ports::BoxFuture;
use kestrel_core::ports::storage::{CancellationToken, FilePicker};

/// Native desktop implementation of [`FilePicker`].
#[derive(Debug, Default, Clone, Copy)]
pub struct DesktopFilePicker;

impl DesktopFilePicker {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl FilePicker for DesktopFilePicker {
    fn pick_attachments(
        &self,
        allow_images: bool,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<PathBuf>, StorageError>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || pick_attachments_sync(allow_images, &cancel))
                .await
                .map_err(|err| StorageError::Io(format!("file picker task failed: {err}")))?
        })
    }
}

fn pick_attachments_sync(
    allow_images: bool,
    cancel: &CancellationToken,
) -> Result<Vec<PathBuf>, StorageError> {
    if cancel.is_cancelled() {
        return Ok(Vec::new());
    }

    #[cfg(target_os = "linux")]
    {
        pick_linux_sync(allow_images, cancel)
    }

    #[cfg(target_os = "macos")]
    {
        let _ = allow_images;
        pick_macos_sync(cancel)
    }

    #[cfg(target_os = "windows")]
    {
        pick_windows_sync(allow_images, cancel)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = allow_images;
        Err(StorageError::Io(
            "native file dialog is not supported on this platform; drag and drop files directly onto the chat"
                .to_owned(),
        ))
    }
}

fn run_dialog_command(
    mut cmd: Command,
    cancel: &CancellationToken,
) -> Result<(Option<i32>, String), std::io::Error> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;

    let stdout_handle = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut out = String::new();
            let _ = pipe.read_to_string(&mut out);
            out
        })
    });

    let status = loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(h) = stdout_handle {
                let _ = h.join();
            }
            return Ok((None, String::new()));
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(40));
    };

    let stdout = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    Ok((status.code(), stdout))
}

#[cfg(target_os = "linux")]
fn pick_linux_sync(
    allow_images: bool,
    cancel: &CancellationToken,
) -> Result<Vec<PathBuf>, StorageError> {
    let mut zenity = Command::new("zenity");
    zenity.args([
        "--file-selection",
        "--multiple",
        "--separator=\n",
        "--title=Attach files",
    ]);
    if allow_images {
        zenity.args([
            "--file-filter=Supported files (Images, PDF, Documents & Code) | *.png *.jpg *.jpeg *.webp *.gif *.pdf *.txt *.md *.markdown *.json *.csv *.tsv *.toml *.yaml *.yml *.xml *.html *.htm *.css *.js *.ts *.tsx *.jsx *.rs *.py *.go *.java *.c *.cpp *.h *.hpp *.sql *.sh *.log",
            "--file-filter=Images | *.png *.jpg *.jpeg *.webp *.gif",
            "--file-filter=Documents & Code | *.pdf *.txt *.md *.markdown *.json *.csv *.tsv *.toml *.yaml *.yml *.xml *.html *.rs *.py *.js *.ts *.sql *.log",
            "--file-filter=All files | *",
        ]);
    } else {
        zenity.args([
            "--file-filter=Documents & Code (PDF, Text, Markdown, Code) | *.pdf *.txt *.md *.markdown *.json *.csv *.tsv *.toml *.yaml *.yml *.xml *.html *.htm *.css *.js *.ts *.tsx *.jsx *.rs *.py *.go *.java *.c *.cpp *.h *.hpp *.sql *.sh *.log",
            "--file-filter=All files | *",
        ]);
    }

    match run_dialog_command(zenity, cancel) {
        Ok((Some(0), stdout)) => return Ok(parse_newline_paths(&stdout)),
        Ok((Some(1 | 5), _)) | Ok((None, _)) => return Ok(Vec::new()),
        Ok((Some(code), _)) => {
            return Err(StorageError::Io(format!(
                "zenity file dialog exited with status {code}"
            )));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(StorageError::Io(format!(
                "failed to launch zenity file dialog: {err}"
            )));
        }
    }

    let mut kdialog = Command::new("kdialog");
    kdialog.args(["--getopenfilename", "--multiple", "--separate-output", "."]);
    match run_dialog_command(kdialog, cancel) {
        Ok((Some(0), stdout)) => Ok(parse_newline_paths(&stdout)),
        Ok((Some(1), _)) | Ok((None, _)) => Ok(Vec::new()),
        Ok((Some(code), _)) => Err(StorageError::Io(format!(
            "kdialog file dialog exited with status {code}"
        ))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(StorageError::Io(
            "no native file dialog found (install 'zenity' or 'kdialog'), or drag and drop files directly onto the chat"
                .to_owned(),
        )),
        Err(err) => Err(StorageError::Io(format!(
            "failed to launch kdialog file dialog: {err}"
        ))),
    }
}

#[cfg(target_os = "macos")]
fn pick_macos_sync(cancel: &CancellationToken) -> Result<Vec<PathBuf>, StorageError> {
    let mut cmd = Command::new("osascript");
    cmd.args([
        "-e",
        "set chosen to choose file with prompt \"Attach files\" with multiple selections allowed",
        "-e",
        "set out to \"\"",
        "-e",
        "repeat with f in chosen",
        "-e",
        "set out to out & POSIX path of f & linefeed",
        "-e",
        "end repeat",
        "-e",
        "return out",
    ]);
    match run_dialog_command(cmd, cancel) {
        Ok((Some(0), stdout)) => Ok(parse_newline_paths(&stdout)),
        Ok((Some(_), _)) | Ok((None, _)) => Ok(Vec::new()),
        Err(err) => Err(StorageError::Io(format!(
            "failed to launch macOS file dialog: {err}"
        ))),
    }
}

#[cfg(target_os = "windows")]
fn pick_windows_sync(
    allow_images: bool,
    cancel: &CancellationToken,
) -> Result<Vec<PathBuf>, StorageError> {
    let filter = if allow_images {
        "Supported files|*.png;*.jpg;*.jpeg;*.webp;*.gif;*.pdf;*.txt;*.md;*.json;*.csv;*.toml;*.yaml;*.yml;*.xml;*.html;*.rs;*.py;*.js;*.ts;*.log|All files|*.*"
    } else {
        "Documents & Code|*.pdf;*.txt;*.md;*.json;*.csv;*.toml;*.yaml;*.yml;*.xml;*.html;*.rs;*.py;*.js;*.ts;*.log|All files|*.*"
    };
    let script = format!(
        "Add-Type -AssemblyName System.Windows.Forms; \
         $d = New-Object System.Windows.Forms.OpenFileDialog; \
         $d.Multiselect = $true; \
         $d.Filter = '{filter}'; \
         if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ \
           $d.FileNames -join \"`n\" \
         }}"
    );
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-STA", "-Command", &script]);
    match run_dialog_command(cmd, cancel) {
        Ok((Some(0), stdout)) => Ok(parse_newline_paths(&stdout)),
        Ok((Some(_), _)) | Ok((None, _)) => Ok(Vec::new()),
        Err(err) => Err(StorageError::Io(format!(
            "failed to launch Windows file dialog: {err}"
        ))),
    }
}

fn parse_newline_paths(stdout: &str) -> Vec<PathBuf> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::parse_newline_paths;
    use std::path::PathBuf;

    #[test]
    fn parse_newline_paths_splits_multi_file_output() {
        let parsed = parse_newline_paths("/tmp/a.png\n\n/tmp/notes.md\r\n/tmp/report.pdf\n");
        assert_eq!(
            parsed,
            vec![
                PathBuf::from("/tmp/a.png"),
                PathBuf::from("/tmp/notes.md"),
                PathBuf::from("/tmp/report.pdf"),
            ]
        );
    }
}
