//! Reading the two config files and merging them, remembering which file each key came from.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use timeshare_app::ports::config::ConfigError;
use toml::{Table, Value};

use super::Res;

/// The name of the project config file.
pub const CONFIG_FILE: &str = "timeshare.toml";
const LOCAL_FILE: &str = "timeshare.local.toml";

/// Where keys came from, for error messages.
pub(super) struct Cx {
    base_file: PathBuf,
    local_file: PathBuf,
    from_local: BTreeSet<Vec<String>>,
}

impl Cx {
    /// An error at `path`, in the file that set that key (or a parent of it).
    pub(super) fn error(&self, path: &[String], message: impl Into<String>) -> ConfigError {
        let local = (1..=path.len()).any(|n| self.from_local.contains(&path[..n]));
        let file = if local {
            &self.local_file
        } else {
            &self.base_file
        };
        ConfigError {
            file: Some(file.clone()),
            key: (!path.is_empty()).then(|| path.join(".")),
            message: message.into(),
        }
    }
}

/// The merged config of the directory `root`.
pub(super) fn read(root: &Path) -> Res<(Value, Cx)> {
    let base_file = root.join(CONFIG_FILE);
    let local_file = root.join(LOCAL_FILE);
    let text = fs::read_to_string(&base_file).map_err(|e| io_error(&base_file, &e))?;
    let mut table = parse_file(&base_file, &text)?;
    // Origin is tracked per key: every path the local file sets is remembered, so an
    // error names the local file exactly when the offending key came from it.
    let mut from_local = BTreeSet::new();
    match fs::read_to_string(&local_file) {
        Ok(text) => merge(
            &mut table,
            parse_file(&local_file, &text)?,
            &mut Vec::new(),
            &mut from_local,
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(io_error(&local_file, &e)),
    }
    let cx = Cx {
        base_file,
        local_file,
        from_local,
    };
    Ok((Value::Table(table), cx))
}

fn io_error(file: &Path, e: &std::io::Error) -> ConfigError {
    ConfigError {
        file: Some(file.to_path_buf()),
        key: None,
        message: format!("cannot read: {e}"),
    }
}

fn parse_file(file: &Path, text: &str) -> Res<Table> {
    toml::from_str(text).map_err(|e| {
        let line = e
            .span()
            .map(|s| text.bytes().take(s.start).filter(|b| *b == b'\n').count() + 1);
        ConfigError {
            file: Some(file.to_path_buf()),
            key: None,
            message: match line {
                Some(line) => format!("line {line}: {}", e.message()),
                None => e.message().to_owned(),
            },
        }
    })
}

/// Tables merge by key; any other value from `local` replaces the one in `base`.
fn merge(
    base: &mut Table,
    local: Table,
    path: &mut Vec<String>,
    from_local: &mut BTreeSet<Vec<String>>,
) {
    for (key, value) in local {
        path.push(key.clone());
        match (base.remove(&key), value) {
            (Some(Value::Table(mut b)), Value::Table(l)) => {
                merge(&mut b, l, path, from_local);
                base.insert(key, Value::Table(b));
            }
            (_, value) => {
                base.insert(key, value);
                from_local.insert(path.clone());
            }
        }
        path.pop();
    }
}
