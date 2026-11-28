use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileType {
    Code,
    Config,
    Docs,
    Data,
    Audio,
    Video,
    Archives,
    Logs,
    Temp,
    Unknown,
}

pub const ALL_FILE_TYPES: &[FileType] = &[
    FileType::Code,
    FileType::Config,
    FileType::Docs,
    FileType::Data,
    FileType::Audio,
    FileType::Video,
    FileType::Archives,
    FileType::Logs,
    FileType::Temp,
    FileType::Unknown,
];

#[derive(Debug, Error)]
#[error("unknown file category `{0}`; choose from: code, config, docs, data, audio, video, archives, logs, temp, unknown")]
pub struct FileTypeError(pub String);

impl FileType {
    pub fn as_str(&self) -> &'static str {
        match self {
            FileType::Code => "code",
            FileType::Config => "config",
            FileType::Docs => "docs",
            FileType::Data => "data",
            FileType::Audio => "audio",
            FileType::Video => "video",
            FileType::Archives => "archives",
            FileType::Logs => "logs",
            FileType::Temp => "temp",
            FileType::Unknown => "unknown",
        }
    }

    pub fn parse_one(s: &str) -> Result<Self, FileTypeError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "code" => Ok(FileType::Code),
            "config" => Ok(FileType::Config),
            "docs" => Ok(FileType::Docs),
            "data" => Ok(FileType::Data),
            "audio" => Ok(FileType::Audio),
            "video" => Ok(FileType::Video),
            "archives" => Ok(FileType::Archives),
            "logs" => Ok(FileType::Logs),
            "temp" => Ok(FileType::Temp),
            "unknown" => Ok(FileType::Unknown),
            other => Err(FileTypeError(other.to_string())),
        }
    }
}

pub fn parse_file_types(inputs: &[String]) -> Result<Vec<FileType>, FileTypeError> {
    let mut set = BTreeSet::new();
    for raw in inputs {
        for part in raw.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                return Err(FileTypeError(String::new()));
            }
            set.insert(FileType::parse_one(trimmed)?);
        }
    }
    Ok(set.into_iter().collect())
}

pub fn detect_shebang_interpreter(first_line: &str) -> Option<&'static str> {
    let rest = first_line.strip_prefix("#!")?.trim();
    let mut parts = rest.split_whitespace();
    let prog = parts.next()?;
    let prog_name = Path::new(prog).file_name()?.to_str()?;
    let interp = if prog_name == "env" {
        let mut prev_flag = false;
        let mut found = None;
        for arg in parts {
            if prev_flag {
                prev_flag = false;
                continue;
            }
            if matches!(arg, "-u" | "-C" | "-P" | "-a" | "-S") {
                prev_flag = true;
                continue;
            }
            if arg.starts_with('-') || arg.contains('=') {
                continue;
            }
            found = Path::new(arg).file_name().and_then(|s| s.to_str());
            break;
        }
        found?
    } else {
        prog_name
    };
    let lower = interp.to_ascii_lowercase();
    if lower.starts_with("python") || lower.starts_with("pypy") {
        Some("python")
    } else if matches!(lower.as_str(), "node" | "nodejs") {
        Some("js")
    } else if matches!(lower.as_str(), "bun" | "tsx" | "deno") {
        Some("ts")
    } else if matches!(lower.as_str(), "sh" | "bash" | "zsh" | "fish" | "ruby" | "perl") {
        Some("script")
    } else {
        None
    }
}

pub fn needs_shebang_check(path: &str) -> bool {
    let p = Path::new(path);
    p.extension().is_none() && classify_file(path, None) == FileType::Unknown
}

pub fn classify_file(path: &str, shebang_line: Option<&str>) -> FileType {
    let p = Path::new(path);
    let name = p
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if name.ends_with('~') || (name.starts_with('#') && name.ends_with('#') && name.len() > 2) {
        return FileType::Temp;
    }
    if name.ends_with(".log")
        || name.contains(".log.")
    {
        return FileType::Logs;
    }
    if matches!(
        name.as_str(),
        "makefile"
            | "gnumakefile"
            | "dockerfile"
            | "containerfile"
            | "rakefile"
            | "gemfile"
            | "justfile"
            | "jenkinsfile"
            | "vagrantfile"
            | "cmakelists.txt"
    ) || name.starts_with("dockerfile.")
    {
        return FileType::Code;
    }
    if matches!(
        name.as_str(),
        ".editorconfig"
            | ".env"
            | ".gitignore"
            | ".ignore"
            | ".gitattributes"
            | ".dockerignore"
            | ".npmrc"
            | ".babelrc"
            | ".eslintrc"
            | ".prettierrc"
            | "package.json"
            | "package-lock.json"
            | "yarn.lock"
            | "bun.lock"
            | "cargo.lock"
            | "cargo.toml"
            | "tsconfig.json"
            | "jsconfig.json"
            | "composer.json"
            | "deno.json"
            | "deno.jsonc"
            | "wrangler.json"
            | "wrangler.jsonc"
            | "biome.json"
            | "biome.jsonc"
            | "turbo.json"
            | "vitest.config.ts"
            | "astro.config.mjs"
            | ".dev.vars.example"
            | ".gitward.json"
    ) || name.starts_with(".env.")
        || name.starts_with(".dev.vars.")
        || is_json_config(&name)
    {
        return FileType::Config;
    }

    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());

    if let Some(ext) = ext.as_deref() {
        return match ext {
            "c" | "h" | "cc" | "hh" | "cpp" | "hpp" | "cxx" | "hxx" | "cs" | "fs" | "fsx"
            | "vb" | "java" | "kt" | "kts" | "scala" | "clj" | "cljs" | "cljc" | "edn"
            | "groovy" | "go" | "rs" | "py" | "pyw" | "pyi" | "pyx" | "rb" | "php" | "pl"
            | "pm" | "r" | "jl" | "lua" | "sh" | "bash" | "zsh" | "fish" | "ps1" | "psm1"
            | "bat" | "cmd" | "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts"
            | "vue" | "svelte" | "astro" | "html" | "htm" | "css" | "scss" | "sass" | "less"
            | "sql" | "swift" | "m" | "mm" | "dart" | "ex" | "exs" | "erl" | "hrl" | "hs"
            | "lhs" | "ml" | "mli" | "elm" | "f" | "f90" | "f95" | "for" | "pas" | "asm"
            | "s" | "v" | "vhd" | "vhdl" | "zig" | "nim" | "sol" | "tf" | "tfvars" | "proto"
            | "graphql" | "gql" | "cmake" => FileType::Code,

            "yaml" | "yml" | "toml" | "ini" | "cfg" | "conf" | "config" | "properties"
            | "env" | "editorconfig" => FileType::Config,

            "md" | "mdx" | "markdown" | "rst" | "txt" | "adoc" | "asciidoc" | "tex" | "org"
            | "pod" => FileType::Docs,

            "json" | "jsonc" | "jsonl" | "ndjson" | "csv" | "tsv" | "xml" | "arff"
            | "parquet" | "arrow" | "feather" | "avro" | "orc" | "h5" | "hdf5" | "hdf"
            | "npy" | "npz" | "mat" | "pkl" | "pickle" | "sqlite" | "sqlite3" | "db"
            | "sqlitedb" | "ipynb" | "geojson" | "kml" | "gpx" | "pstats" => FileType::Data,

            "mp3" | "wav" | "flac" | "aac" | "ogg" | "oga" | "opus" | "m4a" | "aiff" | "aif"
            | "wma" | "mid" | "midi" => FileType::Audio,

            "mp4" | "m4v" | "mkv" | "mov" | "avi" | "webm" | "mpg" | "mpeg" | "m2ts" | "vob"
            | "flv" | "wmv" | "3gp" => FileType::Video,

            "zip" | "gz" | "bz2" | "xz" | "zst" | "zstd" | "tar" | "tgz" | "tbz" | "tbz2"
            | "txz" | "7z" | "rar" | "jar" | "war" | "whl" | "deb" | "rpm" | "iso" | "dmg"
            | "cab" => FileType::Archives,

            "log" | "out" | "err" | "trace" => FileType::Logs,

            "tmp" | "temp" | "bak" | "swp" | "swo" | "orig" | "rej" => FileType::Temp,

            _ => FileType::Unknown,
        };
    }

    if let Some(line) = shebang_line
        && detect_shebang_interpreter(line).is_some() {
            return FileType::Code;
        }
    FileType::Unknown
}

fn is_json_config(name: &str) -> bool {
    if !name.ends_with(".json") && !name.ends_with(".jsonc") {
        return false;
    }
    if name.starts_with('.') {
        return true;
    }
    name.starts_with("tsconfig")
        || name.starts_with("jsconfig")
        || name.ends_with(".config.json")
        || name.ends_with(".config.jsonc")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_common_files_and_shebangs() {
        assert_eq!(classify_file("src/main.rs", None), FileType::Code);
        assert_eq!(classify_file("apps/web/index.astro", None), FileType::Code);
        assert_eq!(classify_file("wrangler.jsonc", None), FileType::Config);
        assert_eq!(classify_file("tsconfig.base.json", None), FileType::Config);
        assert_eq!(classify_file("data/users.json", None), FileType::Data);
        assert_eq!(classify_file("README.md", None), FileType::Docs);
        assert_eq!(
            classify_file("scripts/run", Some("#!/usr/bin/env python3")),
            FileType::Code
        );
        assert_eq!(classify_file("scripts/unknown_file", None), FileType::Unknown);
    }
}
