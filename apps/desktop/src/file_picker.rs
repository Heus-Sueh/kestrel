//! Non-blocking native OS multi-file attachment picker implementing [`FilePicker`].
//!
//! Spawns the platform's native file chooser off the UI thread (`spawn_blocking`) and
//! terminates it cleanly if the application shuts down while the dialog is open.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use kestrel_core::domain::{ClipboardAttachment, MAX_IMAGE_ATTACHMENT_BYTES};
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

    fn read_clipboard_attachments(
        &self,
        allow_images: bool,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<ClipboardAttachment, StorageError>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || read_clipboard_sync(allow_images, &cancel))
                .await
                .map_err(|err| StorageError::Io(format!("clipboard reader task failed: {err}")))?
        })
    }

    fn pick_folder(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Option<PathBuf>, StorageError>> {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || pick_folder_sync(&cancel))
                .await
                .map_err(|err| StorageError::Io(format!("folder picker task failed: {err}")))?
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
            "--file-filter=Supported files (Images, PDF, Documents & Code) | *.png *.jpg *.jpeg *.webp *.gif *.pdf *.docx *.xlsx *.xls *.pptx *.txt *.md *.markdown *.json *.csv *.tsv *.toml *.yaml *.yml *.xml *.html *.htm *.css *.js *.ts *.tsx *.jsx *.rs *.py *.go *.java *.c *.cpp *.h *.hpp *.sql *.sh *.log",
            "--file-filter=Images | *.png *.jpg *.jpeg *.webp *.gif",
            "--file-filter=Documents & Code | *.pdf *.docx *.xlsx *.xls *.pptx *.txt *.md *.markdown *.json *.csv *.tsv *.toml *.yaml *.yml *.xml *.html *.rs *.py *.js *.ts *.sql *.log",
            "--file-filter=All files | *",
        ]);
    } else {
        zenity.args([
            "--file-filter=Documents & Code (PDF, Office, Text, Markdown, Code) | *.pdf *.docx *.xlsx *.xls *.pptx *.txt *.md *.markdown *.json *.csv *.tsv *.toml *.yaml *.yml *.xml *.html *.htm *.css *.js *.ts *.tsx *.jsx *.rs *.py *.go *.java *.c *.cpp *.h *.hpp *.sql *.sh *.log",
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

fn pick_folder_sync(cancel: &CancellationToken) -> Result<Option<PathBuf>, StorageError> {
    if cancel.is_cancelled() {
        return Ok(None);
    }

    #[cfg(target_os = "linux")]
    {
        let mut zenity = Command::new("zenity");
        zenity.args(["--file-selection", "--directory", "--title=Choose a folder"]);
        match run_dialog_command(zenity, cancel) {
            Ok((Some(0), stdout)) => {
                let path = stdout.trim();
                return Ok((!path.is_empty()).then(|| PathBuf::from(path)));
            }
            Ok((Some(1 | 5), _)) | Ok((None, _)) => return Ok(None),
            Ok((Some(code), _)) => {
                return Err(StorageError::Io(format!(
                    "zenity folder dialog exited with status {code}"
                )));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(StorageError::Io(format!(
                    "failed to launch zenity folder dialog: {err}"
                )));
            }
        }

        let mut kdialog = Command::new("kdialog");
        kdialog.args(["--getexistingdirectory", "."]);
        match run_dialog_command(kdialog, cancel) {
            Ok((Some(0), stdout)) => {
                let path = stdout.trim();
                Ok((!path.is_empty()).then(|| PathBuf::from(path)))
            }
            Ok((Some(1), _)) | Ok((None, _)) => Ok(None),
            Ok((Some(code), _)) => Err(StorageError::Io(format!(
                "kdialog folder dialog exited with status {code}"
            ))),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(StorageError::Io(
                "No native folder dialog found (install 'zenity' or 'kdialog'), or enter the folder path under More options."
                    .to_owned(),
            )),
            Err(err) => Err(StorageError::Io(format!(
                "failed to launch kdialog folder dialog: {err}"
            ))),
        }
    }

    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("osascript");
        cmd.args([
            "-e",
            "POSIX path of (choose folder with prompt \"Choose a folder\")",
        ]);
        match run_dialog_command(cmd, cancel) {
            Ok((Some(0), stdout)) => {
                let path = stdout.trim().trim_end_matches('/');
                Ok((!path.is_empty()).then(|| PathBuf::from(path)))
            }
            Ok((Some(_), _)) | Ok((None, _)) => Ok(None),
            Err(err) => Err(StorageError::Io(format!(
                "failed to launch macOS folder dialog: {err}"
            ))),
        }
    }

    #[cfg(target_os = "windows")]
    {
        let script = "Add-Type -AssemblyName System.Windows.Forms; \
             $d = New-Object System.Windows.Forms.FolderBrowserDialog; \
             $d.Description = 'Choose a working folder'; \
             if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { $d.SelectedPath }";
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-STA", "-Command", script]);
        match run_dialog_command(cmd, cancel) {
            Ok((Some(0), stdout)) => {
                let path = stdout.trim();
                Ok((!path.is_empty()).then(|| PathBuf::from(path)))
            }
            Ok((Some(_), _)) | Ok((None, _)) => Ok(None),
            Err(err) => Err(StorageError::Io(format!(
                "failed to launch Windows folder dialog: {err}"
            ))),
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        Err(StorageError::Io(
            "Native folder picker is not supported on this platform.".to_owned(),
        ))
    }
}

fn read_clipboard_sync(
    allow_images: bool,
    cancel: &CancellationToken,
) -> Result<ClipboardAttachment, StorageError> {
    if cancel.is_cancelled() {
        return Ok(ClipboardAttachment::Empty);
    }

    #[cfg(target_os = "linux")]
    {
        read_linux_clipboard_sync(allow_images, cancel)
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = allow_images;
        Ok(ClipboardAttachment::Empty)
    }
}

#[cfg(target_os = "linux")]
fn run_bounded_bytes(
    mut cmd: Command,
    max_bytes: usize,
    cancel: &CancellationToken,
) -> Result<Option<Vec<u8>>, std::io::Error> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;

    let stdout_handle = child.stdout.take().map(|pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe
                .take((max_bytes.saturating_add(1)) as u64)
                .read_to_end(&mut buf);
            buf
        })
    });

    let status = loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(h) = stdout_handle {
                let _ = h.join();
            }
            return Ok(None);
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        std::thread::sleep(Duration::from_millis(15));
    };

    let bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    if status.success() && bytes.len() <= max_bytes {
        Ok(Some(bytes))
    } else {
        Ok(None)
    }
}

#[cfg(target_os = "linux")]
fn read_linux_clipboard_sync(
    allow_images: bool,
    cancel: &CancellationToken,
) -> Result<ClipboardAttachment, StorageError> {
    let is_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    if is_wayland {
        let mut list_cmd = Command::new("wl-paste");
        list_cmd.arg("--list-types");
        let Ok(Some(types_bytes)) = run_bounded_bytes(list_cmd, 32 * 1024, cancel) else {
            return Ok(ClipboardAttachment::Empty);
        };
        let types_str = String::from_utf8_lossy(&types_bytes);
        let types: Vec<&str> = types_str.lines().map(str::trim).collect();

        if types.contains(&"text/uri-list") {
            let mut uri_cmd = Command::new("wl-paste");
            uri_cmd.args(["--no-newline", "--type", "text/uri-list"]);
            if let Ok(Some(uri_bytes)) = run_bounded_bytes(uri_cmd, 256 * 1024, cancel) {
                let paths = parse_file_uri_list(&String::from_utf8_lossy(&uri_bytes));
                if !paths.is_empty() {
                    return Ok(ClipboardAttachment::FilePaths(paths));
                }
            }
        }

        if allow_images {
            for (mime, ext) in [
                ("image/png", "png"),
                ("image/jpeg", "jpg"),
                ("image/webp", "webp"),
                ("image/gif", "gif"),
            ] {
                if types.contains(&mime) {
                    let mut img_cmd = Command::new("wl-paste");
                    img_cmd.args(["--type", mime]);
                    if let Ok(Some(img_bytes)) =
                        run_bounded_bytes(img_cmd, MAX_IMAGE_ATTACHMENT_BYTES, cancel)
                        && !img_bytes.is_empty()
                    {
                        return Ok(ClipboardAttachment::Image {
                            filename: format!("pasted-image.{ext}"),
                            bytes: img_bytes,
                        });
                    }
                }
            }
        }
        return Ok(ClipboardAttachment::Empty);
    }

    // X11 fallback via xclip.
    let mut list_cmd = Command::new("xclip");
    list_cmd.args(["-selection", "clipboard", "-t", "TARGETS", "-o"]);
    let Ok(Some(types_bytes)) = run_bounded_bytes(list_cmd, 32 * 1024, cancel) else {
        return Ok(ClipboardAttachment::Empty);
    };
    let types_str = String::from_utf8_lossy(&types_bytes);
    let types: Vec<&str> = types_str.lines().map(str::trim).collect();
    if types.contains(&"text/uri-list") {
        let mut uri_cmd = Command::new("xclip");
        uri_cmd.args(["-selection", "clipboard", "-t", "text/uri-list", "-o"]);
        if let Ok(Some(uri_bytes)) = run_bounded_bytes(uri_cmd, 256 * 1024, cancel) {
            let paths = parse_file_uri_list(&String::from_utf8_lossy(&uri_bytes));
            if !paths.is_empty() {
                return Ok(ClipboardAttachment::FilePaths(paths));
            }
        }
    }
    if allow_images && types.contains(&"image/png") {
        let mut img_cmd = Command::new("xclip");
        img_cmd.args(["-selection", "clipboard", "-t", "image/png", "-o"]);
        if let Ok(Some(img_bytes)) = run_bounded_bytes(img_cmd, MAX_IMAGE_ATTACHMENT_BYTES, cancel)
            && !img_bytes.is_empty()
        {
            return Ok(ClipboardAttachment::Image {
                filename: "pasted-image.png".to_owned(),
                bytes: img_bytes,
            });
        }
    }
    Ok(ClipboardAttachment::Empty)
}

fn parse_file_uri_list(raw: &str) -> Vec<PathBuf> {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let rest = line
                .strip_prefix("file://localhost")
                .or_else(|| line.strip_prefix("file://"))?;
            let decoded = percent_decode(rest);
            (!decoded.is_empty()).then(|| PathBuf::from(decoded))
        })
        .collect()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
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
    use super::{parse_file_uri_list, parse_newline_paths};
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

    #[test]
    fn parse_file_uri_list_decodes_spaces_and_ignores_comments() {
        let parsed = parse_file_uri_list(
            "# comment\nfile:///home/heus/My%20Photo.png\r\nfile://localhost/tmp/doc%201.pdf\nhttps://ignored\n",
        );
        assert_eq!(
            parsed,
            vec![
                PathBuf::from("/home/heus/My Photo.png"),
                PathBuf::from("/tmp/doc 1.pdf"),
            ]
        );
    }
}
