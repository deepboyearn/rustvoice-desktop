use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const REQUIRED: [&str; 3] = ["model.bin", "config.json", "tokenizer.json"];
const OPTIONAL: [&str; 4] = [
    "vocabulary.json",
    "vocabulary.txt",
    "preprocessor_config.json",
    "generation_config.json",
];

pub fn validate_model(folder: &Path) -> Result<(), String> {
    for name in REQUIRED {
        if !fs::metadata(folder.join(name)).is_ok_and(|file| file.is_file() && file.len() > 0) {
            return Err(format!(
                "Select a CTranslate2 Whisper model folder containing {name}."
            ));
        }
    }
    Ok(())
}

pub fn import_model(zip_path: &Path) -> anyhow::Result<PathBuf> {
    import_into(zip_path, &models_dir()?)
}

fn models_dir() -> anyhow::Result<PathBuf> {
    Ok(user_dir()?.join("Models"))
}

fn user_dir() -> anyhow::Result<PathBuf> {
    Ok(std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("Windows user data folder is unavailable."))?
        .join("RustVoice Desktop"))
}

pub(crate) fn runtime_dir() -> Option<PathBuf> {
    user_dir().ok().map(|dir| dir.join("Runtime-v1"))
}

const RELEASE: &str =
    "https://github.com/deepboyearn/rustvoice-desktop/releases/download/setup-v0.1.1";
const MODEL_FILE: &str = "RustVoiceDesktop-Apex-CT2.zip";
const MODEL_SIZE: u64 = 819_113_599;
const MODEL_HASH: &str = "6b8df97c55bcba913f304fd1a366263808dc7a766094a1a6054d0e548e3f19e4";
const RUNTIME_FILE: &str = "RustVoiceDesktop-Runtime-x64.zip";
const RUNTIME_METADATA: &str = include_str!("../installer/runtime-asset.txt");

fn runtime_asset() -> (u64, &'static str) {
    let (size, hash) = RUNTIME_METADATA
        .trim()
        .split_once(' ')
        .expect("runtime asset metadata");
    (size.parse().expect("runtime archive size"), hash)
}

pub fn download_size_mb(download_model: bool) -> u64 {
    let runtime = if crate::transcriber::worker_runtime_available() {
        0
    } else {
        runtime_asset().0
    };
    let model = if download_model { MODEL_SIZE } else { 0 };
    (runtime + model).div_ceil(1_000_000)
}

fn verified_archive(path: &Path, size: u64, hash: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        fs::metadata(path)?.len() == size,
        "The downloaded package has an unexpected size."
    );
    let mut reader = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 1024 * 1024];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    let observed = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    anyhow::ensure!(
        observed.eq_ignore_ascii_case(hash),
        "The downloaded package did not pass checksum verification."
    );
    Ok(())
}

fn download_archive(
    url: &str,
    path: &Path,
    size: u64,
    progress: &mut impl FnMut(u64),
) -> anyhow::Result<()> {
    let curl = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join("curl.exe");
    let mut command = Command::new(curl);
    command
        .args([
            "-q",
            "--fail",
            "--location",
            "--silent",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "20",
            "--max-time",
            "7200",
            "--max-filesize",
            &size.to_string(),
            "--output",
        ])
        .arg(path)
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .map_err(|error| anyhow::anyhow!("Could not start Windows curl: {error}"))?;
    loop {
        progress(fs::metadata(path).map_or(0, |file| file.len()));
        if let Some(status) = child.try_wait()? {
            anyhow::ensure!(status.success(), "Download failed. If the GitHub release is private, sign in to GitHub in your browser and use the release assets.");
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

pub fn install_runtime(archive: &Path) -> anyhow::Result<()> {
    if crate::transcriber::worker_runtime_available() {
        return Ok(());
    }
    let (size, hash) = runtime_asset();
    verified_archive(archive, size, hash)?;
    let root = user_dir()?;
    fs::create_dir_all(&root)?;
    let destination = runtime_dir().expect("user data folder");
    let staging = tempfile::Builder::new()
        .prefix("runtime-")
        .tempdir_in(&root)?;
    zip::ZipArchive::new(File::open(archive)?)?.extract(staging.path())?;
    anyhow::ensure!(
        crate::transcriber::python_setup(staging.path()).is_some(),
        "The runtime archive does not contain Python."
    );
    fs::rename(staging.path(), &destination)?;
    Ok(())
}

pub fn download_model(
    existing_model: Option<PathBuf>,
    mut progress: impl FnMut(u8),
) -> anyhow::Result<PathBuf> {
    let models = models_dir()?;
    fs::create_dir_all(&models)?;
    let staging = tempfile::Builder::new()
        .prefix("download-")
        .tempdir_in(&models)?;
    let (runtime_size, _) = runtime_asset();
    let runtime_bytes = if crate::transcriber::worker_runtime_available() {
        0
    } else {
        runtime_size
    };
    let model_bytes = if existing_model.is_some() {
        0
    } else {
        MODEL_SIZE
    };
    let total = runtime_bytes + model_bytes;
    let mut report = |completed: u64| {
        progress(if total == 0 {
            100
        } else {
            (completed.min(total) * 100 / total) as u8
        });
    };
    if runtime_bytes > 0 {
        let archive = staging.path().join(RUNTIME_FILE);
        download_archive(
            &format!("{RELEASE}/{RUNTIME_FILE}"),
            &archive,
            runtime_size,
            &mut report,
        )?;
        install_runtime(&archive)?;
    }
    if let Some(model) = existing_model {
        report(total);
        return Ok(model);
    }
    let url = option_env!("RUSTVOICE_MODEL_URL")
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{RELEASE}/{MODEL_FILE}"));
    let archive = staging.path().join(MODEL_FILE);
    download_archive(&url, &archive, MODEL_SIZE, &mut |bytes| {
        report(runtime_bytes + bytes)
    })?;
    verified_archive(&archive, MODEL_SIZE, MODEL_HASH)?;
    import_into(&archive, &models)
}

fn import_into(zip_path: &Path, models: &Path) -> anyhow::Result<PathBuf> {
    let mut archive = zip::ZipArchive::new(File::open(zip_path)?)?;
    anyhow::ensure!(
        archive.len() <= 4096,
        "The model ZIP contains too many entries."
    );
    let mut root = None;
    let mut files = Vec::new();
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let path = entry
            .enclosed_name()
            .ok_or_else(|| anyhow::anyhow!("The ZIP contains an unsafe path."))?;
        if entry.is_file() && path.file_name().is_some_and(|name| name == "model.bin") {
            anyhow::ensure!(
                root.is_none(),
                "The ZIP must contain exactly one model.bin."
            );
            root = path.parent().map(Path::to_path_buf);
        }
        files.push((index, path));
    }
    let root = root.ok_or_else(|| anyhow::anyhow!("The ZIP does not contain model.bin."))?;
    fs::create_dir_all(models)?;
    let temp = tempfile::Builder::new()
        .prefix("model-")
        .tempdir_in(models)?;
    let mut names = HashSet::new();
    for (index, path) in files {
        if path.parent() != Some(root.as_path()) {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !REQUIRED.contains(&name) && !OPTIONAL.contains(&name) {
            continue;
        }
        let mut entry = archive.by_index(index)?;
        anyhow::ensure!(
            names.insert(name.to_owned()),
            "The ZIP contains duplicate model files."
        );
        anyhow::ensure!(
            entry.is_file() && !entry.is_symlink(),
            "The ZIP contains a model file that is not a regular file."
        );
        let max_bytes = if name == "model.bin" {
            8 * 1024_u64.pow(3)
        } else {
            64 * 1024_u64.pow(2)
        };
        anyhow::ensure!(
            entry.size() <= max_bytes,
            "The ZIP contains an oversized {name}."
        );
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(temp.path().join(name))?;
        let copied = io::copy(&mut (&mut entry).take(max_bytes + 1), &mut output)?;
        anyhow::ensure!(
            copied == entry.size(),
            "The ZIP contains an invalid {name}."
        );
    }
    validate_model(temp.path()).map_err(anyhow::Error::msg)?;
    Ok(temp.keep())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_zip(path: &Path, names: &[&str]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        for name in names {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"fixture").unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn imports_a_nested_model_and_only_its_recognition_files() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("model.zip");
        make_zip(
            &archive,
            &[
                "voice/model.bin",
                "voice/config.json",
                "voice/tokenizer.json",
                "voice/extra.exe",
            ],
        );
        let model = import_into(&archive, &temp.path().join("models")).unwrap();
        validate_model(&model).unwrap();
        assert!(!model.join("extra.exe").exists());
    }

    #[test]
    fn failed_import_leaves_no_partial_model_and_rejects_escaping_entries() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("model.zip");
        let models = temp.path().join("models");
        make_zip(&archive, &["model.bin", "config.json"]);
        assert!(import_into(&archive, &models).is_err());
        assert_eq!(models.read_dir().unwrap().count(), 0);
        make_zip(
            &archive,
            &["model.bin", "config.json", "tokenizer.json", "../escape"],
        );
        assert!(import_into(&archive, &models).is_err());
        assert!(!temp.path().join("escape").exists());
    }
}
