use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read};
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
    Ok(std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("Windows user data folder is unavailable."))?
        .join("RustVoice Desktop")
        .join("Models"))
}

pub fn download_model(mut progress: impl FnMut(u8)) -> anyhow::Result<PathBuf> {
    let url = option_env!("RUSTVOICE_MODEL_URL").unwrap_or(concat!(
        "https://github.com/deepboyearn/rustvoice-desktop/releases/download/",
        "apex-ct2-v1/RustVoiceDesktop-Apex-CT2.zip"
    ));
    let models = models_dir()?;
    fs::create_dir_all(&models)?;
    let staging = tempfile::Builder::new()
        .prefix("download-")
        .tempdir_in(&models)?;
    let zip = staging.path().join("model.zip");
    let mut command = Command::new(crate::transcriber::python_exe());
    command
        .args([
            "-I",
            "-B",
            "-c",
            include_str!("../python/download_model.py"),
            url,
        ])
        .arg(&zip)
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn()?;
    let output = child.stdout.take().expect("piped stdout");
    let mut error = None;
    for line in BufReader::new(output).lines().map_while(Result::ok) {
        if let Ok(percent) = line.parse::<u8>() {
            progress(percent);
        } else {
            error = Some(line);
        }
    }
    let status = child.wait()?;
    anyhow::ensure!(
        status.success(),
        "{}",
        error
            .as_deref()
            .unwrap_or("The model download did not complete.")
    );
    import_into(&zip, &models)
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
