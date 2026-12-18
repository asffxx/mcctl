//! Native file and folder pickers: zenity/kdialog on Linux, WinForms on Windows.

use std::path::{Path, PathBuf};

/// A file-type filter shown in the picker dialog.
pub struct FileFilter<'a> {
    pub name: &'a str,
    pub extensions: &'a [&'a str],
}

/// Ask the user for an existing file. `Ok(None)` means the dialog was cancelled.
pub fn pick_file(
    title: &str,
    start: &Path,
    filter: Option<&FileFilter<'_>>,
) -> Result<Option<PathBuf>, String> {
    pick(title, start, filter, false)
}

/// Ask the user for a folder. `Ok(None)` means the dialog was cancelled.
pub fn pick_folder(title: &str, start: &Path) -> Result<Option<PathBuf>, String> {
    pick(title, start, None, true)
}

#[cfg(unix)]
fn pick(
    title: &str,
    start: &Path,
    filter: Option<&FileFilter<'_>>,
    folder: bool,
) -> Result<Option<PathBuf>, String> {
    use std::process::{Command, Stdio};

    fn run(mut cmd: Command) -> Result<Option<PathBuf>, std::io::Error> {
        let out = cmd.stdin(Stdio::null()).output()?;
        if !out.status.success() {
            // Dialog tools exit non-zero when the user cancels.
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok(if text.is_empty() {
            None
        } else {
            Some(PathBuf::from(text))
        })
    }

    let start_dir = start.to_string_lossy().into_owned();
    let pattern = filter
        .map(|f| glob_pattern(f.extensions))
        .unwrap_or_default();
    let mut errors: Vec<String> = Vec::new();

    // zenity-compatible dialogs (qarma and yad accept the same flags).
    for tool in ["zenity", "qarma", "yad"] {
        let mut cmd = Command::new(tool);
        cmd.arg("--file-selection").args(["--title", title]);
        if folder {
            cmd.arg("--directory");
        }
        if let Some(f) = filter {
            cmd.arg(format!("--file-filter={} | {}", f.name, pattern));
        }
        cmd.arg(format!("--filename={}", start_dir.trim_end_matches('/')));
        match run(cmd) {
            Ok(result) => return Ok(result),
            Err(e) => errors.push(format!("{}: {}", tool, e)),
        }
    }

    // KDE fallback.
    let mut cmd = Command::new("kdialog");
    cmd.args(["--title", title]);
    if folder {
        cmd.arg("--getexistingdirectory").arg(&start_dir);
    } else {
        cmd.arg("--getopenfilename").arg(&start_dir);
        if let Some(f) = filter {
            cmd.arg(format!("{} | {}", f.name, pattern));
        }
    }
    match run(cmd) {
        Ok(result) => Ok(result),
        Err(e) => {
            errors.push(format!("kdialog: {}", e));
            Err(format!("no file dialog available ({})", errors.join(", ")))
        }
    }
}

#[cfg(windows)]
fn pick(
    title: &str,
    start: &Path,
    filter: Option<&FileFilter<'_>>,
    folder: bool,
) -> Result<Option<PathBuf>, String> {
    use std::process::{Command, Stdio};

    let title = ps_quote(title);
    let start = ps_quote(&start.to_string_lossy());
    let script = if folder {
        format!(
            "Add-Type -AssemblyName System.Windows.Forms | Out-Null\n\
             $d = New-Object System.Windows.Forms.FolderBrowserDialog\n\
             $d.Description = {title}\n\
             $d.SelectedPath = {start}\n\
             $d.ShowNewFolderButton = $true\n\
             if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ [Console]::Out.Write($d.SelectedPath) }}"
        )
    } else {
        let filter = match filter {
            Some(f) if !f.extensions.is_empty() => {
                let patterns = f
                    .extensions
                    .iter()
                    .map(|e| format!("*.{}", e))
                    .collect::<Vec<_>>()
                    .join(";");
                format!("{} ({})|{}|All files (*.*)|*.*", f.name, patterns, patterns)
            }
            _ => "All files (*.*)|*.*".to_string(),
        };
        let filter = ps_quote(&filter);
        format!(
            "Add-Type -AssemblyName System.Windows.Forms | Out-Null\n\
             $d = New-Object System.Windows.Forms.OpenFileDialog\n\
             $d.Title = {title}\n\
             $d.InitialDirectory = {start}\n\
             $d.Filter = {filter}\n\
             $d.CheckFileExists = $true\n\
             if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ [Console]::Out.Write($d.FileName) }}"
        )
    };
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-STA", "-Command", &script])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("powershell: {}", e))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            "file dialog failed".into()
        } else {
            err
        });
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim().trim_start_matches('\u{feff}').trim();
    Ok(if text.is_empty() {
        None
    } else {
        Some(PathBuf::from(text))
    })
}

/// Quote a value for a single-quoted PowerShell string literal.
#[cfg(any(windows, test))]
fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Turn `["png", "jpg"]` into `*.png *.jpg` for GTK-style file filters.
#[cfg(any(unix, test))]
fn glob_pattern(extensions: &[&str]) -> String {
    extensions
        .iter()
        .map(|e| format!("*.{}", e))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powershell_values_escape_single_quotes() {
        assert_eq!(ps_quote(r"C:\it's"), r"'C:\it''s'");
        assert_eq!(ps_quote("plain"), "'plain'");
    }

    #[test]
    fn glob_pattern_lists_extensions() {
        assert_eq!(glob_pattern(&["png", "jpg"]), "*.png *.jpg");
        assert_eq!(glob_pattern(&[]), "");
    }
}
