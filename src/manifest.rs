use std::{fs, io, path::Path};

use toml_edit::{value, DocumentMut, InlineTable, Item, TableLike, Value};

const DEPENDENCY_TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

/// Keys that select where a dependency comes from.
const SOURCE_KEYS: [&str; 8] = [
    "version",
    "git",
    "branch",
    "tag",
    "rev",
    "registry",
    "registry-index",
    "path",
];

/// Point each dependency on `crate_name` in the manifests below `dir` to `crate_path`.
///
/// Features and renames do not change. Returns the number of changed dependencies. A
/// manifest that is not valid TOML, such as a template, is skipped with a message.
pub fn use_local_crate(dir: &Path, crate_name: &str, crate_path: &str) -> io::Result<usize> {
    let mut changed = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        // This is false for symlinks, so the walk stays in the repository.
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            if entry.file_name() != ".git" && entry.file_name() != "target" {
                changed += use_local_crate(&path, crate_name, crate_path)?;
            }
        } else if file_type.is_file() && entry.file_name() == "Cargo.toml" {
            let mut manifest = match fs::read_to_string(&path)?.parse::<DocumentMut>() {
                Ok(manifest) => manifest,
                Err(error) => {
                    println!("[-] Skipped {path:?}, because it is not valid TOML: {error}");
                    continue;
                }
            };
            let changed_here = edit_manifest(&mut manifest, crate_name, crate_path);
            if changed_here > 0 {
                fs::write(&path, manifest.to_string())?;
            }
            changed += changed_here;
        }
    }
    Ok(changed)
}

fn edit_manifest(manifest: &mut DocumentMut, crate_name: &str, crate_path: &str) -> usize {
    let mut changed = edit_dependency_tables(manifest.as_table_mut(), crate_name, crate_path);
    if let Some(workspace) = table_mut(manifest.as_table_mut(), "workspace") {
        changed += edit_dependency_tables(workspace, crate_name, crate_path);
    }
    if let Some(targets) = table_mut(manifest.as_table_mut(), "target") {
        changed += targets
            .iter_mut()
            .filter_map(|(_, target)| target.as_table_like_mut())
            .map(|target| edit_dependency_tables(target, crate_name, crate_path))
            .sum::<usize>();
    }
    changed
}

fn edit_dependency_tables(parent: &mut dyn TableLike, crate_name: &str, crate_path: &str) -> usize {
    let mut changed = 0;
    for table_name in DEPENDENCY_TABLES {
        let Some(dependencies) = table_mut(parent, table_name) else {
            continue;
        };
        for (key, dependency) in dependencies.iter_mut() {
            let package = dependency
                .get("package")
                .and_then(Item::as_str)
                .unwrap_or(key.get());
            // The workspace manifest gives the source of an inherited dependency.
            if package != crate_name || dependency.get("workspace").is_some() {
                continue;
            }
            if let Some(options) = dependency.as_table_like_mut() {
                for source_key in SOURCE_KEYS {
                    options.remove(source_key);
                }
                options.insert("path", value(crate_path));
            } else {
                let options = InlineTable::from_iter([("path", crate_path)]);
                *dependency = Item::Value(Value::InlineTable(options));
            }
            changed += 1;
        }
    }
    changed
}

fn table_mut<'a>(parent: &'a mut dyn TableLike, key: &str) -> Option<&'a mut dyn TableLike> {
    parent.get_mut(key)?.as_table_like_mut()
}

#[cfg(test)]
mod tests {
    use super::*;

    use tempfile::tempdir;

    fn edited(manifest: &str) -> (usize, String) {
        let mut manifest = manifest.parse().unwrap();
        let changed = edit_manifest(&mut manifest, "deku", "/deku");
        (changed, manifest.to_string())
    }

    #[test]
    fn replaces_source_and_keeps_options() {
        let (changed, manifest) = edited(
            r#"[dependencies]
deku = "0.20"
log = "0.4"
[dev-dependencies]
deku = { git = "https://example.com/deku", rev = "abc", default-features = false }
[target.'cfg(unix)'.build-dependencies.deku]
version = "0.20"
features = ["bits"]
"#,
        );
        assert_eq!(
            (changed, manifest.as_str()),
            (
                3,
                r#"[dependencies]
deku = { path = "/deku" }
log = "0.4"
[dev-dependencies]
deku = { default-features = false , path = "/deku" }
[target.'cfg(unix)'.build-dependencies.deku]
features = ["bits"]
path = "/deku"
"#
            )
        );
    }

    #[test]
    fn matches_the_package_and_not_the_key() {
        let (changed, manifest) = edited(
            r#"[dependencies]
bits = { package = "deku", version = "0.20" }
deku = { package = "other", version = "1" }
"#,
        );
        assert_eq!(
            (changed, manifest.as_str()),
            (
                1,
                r#"[dependencies]
bits = { package = "deku", path = "/deku" }
deku = { package = "other", version = "1" }
"#
            )
        );
    }

    #[test]
    fn edits_every_member_of_a_workspace() {
        let repo = tempdir().unwrap();
        let root = repo.path();
        let inherited = "[dependencies]\ndeku = { workspace = true }\n";
        let invalid = "name = {{ project }}";
        for dir in ["direct", "inherits", "template", "target"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        let workspace = "[workspace.dependencies]\ndeku = \"0.21\"\n";
        let direct = "[dependencies]\ndeku = \"0.21\"\n";
        fs::write(root.join("Cargo.toml"), workspace).unwrap();
        fs::write(root.join("direct/Cargo.toml"), direct).unwrap();
        fs::write(root.join("inherits/Cargo.toml"), inherited).unwrap();
        fs::write(root.join("template/Cargo.toml"), invalid).unwrap();
        fs::write(root.join("target/Cargo.toml"), direct).unwrap();

        let changed = use_local_crate(root, "deku", "/deku").unwrap();

        let read = |path| fs::read_to_string(root.join(path)).unwrap();
        assert_eq!(changed, 2);
        assert_eq!(
            read("Cargo.toml"),
            "[workspace.dependencies]\ndeku = { path = \"/deku\" }\n"
        );
        assert_eq!(
            read("direct/Cargo.toml"),
            "[dependencies]\ndeku = { path = \"/deku\" }\n"
        );
        assert_eq!(read("inherits/Cargo.toml"), inherited);
        assert_eq!(read("template/Cargo.toml"), invalid);
        assert_eq!(read("target/Cargo.toml"), direct);
    }
}
