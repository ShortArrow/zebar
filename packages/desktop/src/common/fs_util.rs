use std::{
  fs::{self, DirEntry},
  path::Path,
};

use anyhow::Context;
use serde::de::DeserializeOwned;

/// Reads a JSON file and parses it into the specified type.
///
/// Returns the parsed type `T` if successful.
pub fn read_and_parse_json<T: DeserializeOwned>(
  path: &Path,
) -> anyhow::Result<T> {
  let content = fs::read_to_string(path)
    .with_context(|| format!("Failed to read file: {}", path.display()))?;

  serde_json::from_str(&content).with_context(|| {
    format!("Failed to parse JSON from file: {}", path.display())
  })
}

/// Returns whether the path has the given extension.
pub fn has_extension(path: &Path, extension: &str) -> bool {
  path
    .file_name()
    .and_then(|name| name.to_str())
    .map(|name| name.ends_with(extension))
    .unwrap_or(false)
}

/// Recursively copies a directory and all its contents to a new file
/// location.
///
/// Optionally replaces existing files in the destination directory if
/// `override_existing` is `true`.
pub fn copy_dir_all(
  src_dir: &Path,
  dest_dir: &Path,
  override_existing: bool,
) -> anyhow::Result<()> {
  fs::create_dir_all(dest_dir)?;

  visit_deep(src_dir, &mut |entry| {
    let Ok(dest_path) = entry
      .path()
      .strip_prefix(src_dir)
      .map(|rel_path| dest_dir.join(rel_path))
    else {
      return;
    };

    if entry.path().is_dir() {
      if let Err(err) = fs::create_dir_all(&dest_path) {
        error!("Failed to create directory: {}", err);
      }
    } else if override_existing || !dest_path.exists() {
      if let Err(err) = fs::copy(entry.path(), dest_path) {
        error!("Failed to copy file: {}", err);
      }
    }
  })
}

/// Copies a template directory to `dest_dir`, then renders every file
/// with a `.tera` extension and drops that extension from its name.
///
/// Returns an error and writes nothing if `dest_dir` already exists, as
/// rendering would replace the files there that share a template's name.
pub fn instantiate_template(
  template_dir: &Path,
  dest_dir: &Path,
  context: &tera::Context,
) -> anyhow::Result<()> {
  if dest_dir.exists() {
    anyhow::bail!(
      "{} already exists. Choose another name.",
      dest_dir.display()
    );
  }

  tracing::info!(
    "Copying template from {} to {}",
    template_dir.display(),
    dest_dir.display()
  );

  copy_dir_all(template_dir, dest_dir, false)?;

  visit_deep(dest_dir, &mut |entry| {
    if let Some(file_name) = entry.file_name().to_str() {
      if file_name.ends_with(".tera") {
        let path = entry.path();

        if let Ok(contents) = fs::read_to_string(&path) {
          if let Ok(result) = tera::Tera::one_off(&contents, context, true)
          {
            let _ = fs::write(&path, result);
          }

          let file_name = file_name.replace(".tera", "");
          let _ = fs::rename(&path, path.with_file_name(file_name));
        }
      }
    }
  })
}

/// Recursively visit files in a directory.
///
/// The callback is invoked for each entry in the directory.
pub fn visit_deep<F>(dir: &Path, callback: &mut F) -> anyhow::Result<()>
where
  F: FnMut(&DirEntry),
{
  if dir.is_dir() {
    let read_dir = std::fs::read_dir(dir).with_context(|| {
      format!("Failed to read directory {}.", dir.display())
    })?;

    for entry in read_dir {
      let entry = entry?;
      let path = entry.path();

      callback(&entry);

      if path.is_dir() {
        visit_deep(&path, callback)?;
      }
    }
  }

  Ok(())
}

#[cfg(test)]
mod tests {
  use std::path::PathBuf;

  use super::*;

  /// Creates an empty directory for one test and returns its path.
  fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
      "zebar-fs-util-{}-{}",
      std::process::id(),
      name
    ));

    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
  }

  /// Writes a template with one rendered file and returns its path.
  fn pack_template(root: &Path) -> PathBuf {
    let template_dir = root.join("template");

    fs::create_dir_all(&template_dir).unwrap();
    fs::write(template_dir.join("zpack.json.tera"), "{{ PACK_NAME }}")
      .unwrap();
    template_dir
  }

  fn pack_context() -> tera::Context {
    let mut context = tera::Context::new();
    context.insert("PACK_NAME", "new-pack");
    context
  }

  #[test]
  fn template_is_rendered_into_a_new_directory() {
    let root = scratch_dir("new");
    let dest_dir = root.join("pack");

    instantiate_template(
      &pack_template(&root),
      &dest_dir,
      &pack_context(),
    )
    .unwrap();

    assert_eq!(
      fs::read_to_string(dest_dir.join("zpack.json")).unwrap(),
      "new-pack"
    );
    assert!(!dest_dir.join("zpack.json.tera").exists());
  }

  #[test]
  fn empty_existing_directory_is_refused_and_stays_empty() {
    let root = scratch_dir("empty");
    let dest_dir = root.join("pack");

    fs::create_dir_all(&dest_dir).unwrap();

    let result = instantiate_template(
      &pack_template(&root),
      &dest_dir,
      &pack_context(),
    );

    let message = result.unwrap_err().to_string();
    assert!(message.contains(&dest_dir.display().to_string()));
    assert!(message.contains("Choose another name."));
    assert_eq!(fs::read_dir(&dest_dir).unwrap().count(), 0);
  }

  #[test]
  fn existing_directory_is_refused_and_left_as_it_was() {
    let root = scratch_dir("existing");
    let dest_dir = root.join("pack");

    fs::create_dir_all(&dest_dir).unwrap();
    fs::write(dest_dir.join("zpack.json"), "the user's pack").unwrap();
    fs::write(dest_dir.join("notes.tera"), "{{ PACK_NAME }}").unwrap();

    let result = instantiate_template(
      &pack_template(&root),
      &dest_dir,
      &pack_context(),
    );

    assert!(result.is_err());
    assert_eq!(
      fs::read_to_string(dest_dir.join("zpack.json")).unwrap(),
      "the user's pack"
    );
    assert_eq!(
      fs::read_to_string(dest_dir.join("notes.tera")).unwrap(),
      "{{ PACK_NAME }}"
    );
  }
}
