use std::{collections::BTreeMap, fs, io, path::Path};

use tracing::error;

/// Name of the file in the browser data folder that holds the record.
const RECORD_FILE_NAME: &str = "pack-data-dirs.json";

/// Which folder of the browser data folder each widget pack keeps its
/// browser data (i.e. `localStorage`) in.
///
/// A pack keeps its data in the folder named after its ID, unless the
/// record names another folder for it. The record names another folder
/// for a pack only in these cases:
///
/// - The pack was renamed and its data was not moved, because the move
///   failed or would have touched another pack's folder. The pack keeps
///   the folder it had, so its widgets open with their data. It is
///   recorded so while the move is still tried, too.
/// - The folder named after the pack's ID is the recorded folder of
///   another pack. The pack gets a folder of its own, so it does not open
///   with the other pack's data.
///
/// The record is kept in a file in the browser data folder, so it holds
/// after the app restarts and goes when that folder is removed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PackDataDirs {
  /// Folder name by pack ID, for the packs whose folder is not named
  /// after their ID.
  dir_names: BTreeMap<String, String>,
}

impl PackDataDirs {
  /// Reads the record from `cache_dir`. A record that is missing is an
  /// empty one, and so is one that cannot be read, which is logged.
  pub fn load(cache_dir: &Path) -> Self {
    let path = cache_dir.join(RECORD_FILE_NAME);

    let dir_names = match fs::read_to_string(&path) {
      Err(err) if err.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
      read => read
        .map_err(|err| err.to_string())
        .and_then(|json| {
          serde_json::from_str(&json).map_err(|err| err.to_string())
        })
        .unwrap_or_else(|err| {
          error!("Cannot read {}: {}", path.display(), err);
          BTreeMap::new()
        }),
    };

    Self { dir_names }
  }

  /// Writes the record to `cache_dir`, creating the folder if needed. The
  /// record that was there is replaced as a whole or not at all.
  pub fn save(&self, cache_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(cache_dir)?;

    let new_path = cache_dir.join(format!("{RECORD_FILE_NAME}.new"));
    fs::write(&new_path, serde_json::to_string_pretty(&self.dir_names)?)?;
    fs::rename(new_path, cache_dir.join(RECORD_FILE_NAME))
  }

  /// Returns the name of the folder the pack keeps its data in: the
  /// recorded one, or else the pack's ID.
  pub fn dir_name(&self, pack_id: &str) -> String {
    self
      .dir_names
      .get(pack_id)
      .cloned()
      .unwrap_or_else(|| pack_id.to_string())
  }

  /// Whether the folder named `dir_name` is the recorded folder of a pack
  /// other than `pack_id`. Names that differ only in case are one folder.
  pub fn is_dir_of_another_pack(
    &self,
    dir_name: &str,
    pack_id: &str,
  ) -> bool {
    self.dir_names.iter().any(|(id, name)| {
      id != pack_id && name.to_lowercase() == dir_name.to_lowercase()
    })
  }

  /// Records that the pack `old_id` is now `new_id` and keeps its data in
  /// the folder named `dir_name`. Nothing is recorded for `new_id` when
  /// that folder is named after it.
  pub fn renamed(&mut self, old_id: &str, new_id: &str, dir_name: &str) {
    self.dir_names.remove(old_id);

    if dir_name == new_id {
      self.dir_names.remove(new_id);
    } else {
      self
        .dir_names
        .insert(new_id.to_string(), dir_name.to_string());
    }
  }

  /// Forgets the folder of a pack that is no longer there.
  pub fn forget(&mut self, pack_id: &str) {
    self.dir_names.remove(pack_id);
  }

  /// Returns the name of the folder the pack opens its data in, and
  /// records a folder of its own for it first when the folder named
  /// after its ID is the recorded folder of another pack.
  ///
  /// The record of a pack that is not in `live_pack_ids` does not keep the
  /// folder from this pack, and is dropped. The pack's own record is
  /// dropped when its folder is gone while the folder named after the
  /// pack's ID is there and is no other pack's.
  ///
  /// `exists` says whether there is a folder of a name on disk.
  pub fn dir_name_to_open(
    &mut self,
    pack_id: &str,
    live_pack_ids: &[String],
    exists: impl Fn(&str) -> bool,
  ) -> String {
    let folder_is_gone = self
      .dir_names
      .get(pack_id)
      .is_some_and(|dir_name| !exists(dir_name));

    if folder_is_gone
      && exists(pack_id)
      && !self.is_dir_of_another_pack(pack_id, pack_id)
    {
      self.dir_names.remove(pack_id);
    }

    if !self.dir_names.contains_key(pack_id) {
      self.dir_names.retain(|id, dir_name| {
        live_pack_ids.contains(id)
          || dir_name.to_lowercase() != pack_id.to_lowercase()
      });
    }

    if !self.dir_names.contains_key(pack_id)
      && self.is_dir_of_another_pack(pack_id, pack_id)
    {
      let own_name = (1u32..)
        .map(|n| format!("{pack_id}.own-{n}"))
        .find(|name| {
          !exists(name) && !self.is_dir_of_another_pack(name, pack_id)
        })
        .expect("an unused folder name");

      self.dir_names.insert(pack_id.to_string(), own_name);
    }

    self.dir_name(pack_id)
  }
}

#[cfg(test)]
mod tests {
  use std::path::PathBuf;

  use super::*;

  fn live(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| id.to_string()).collect()
  }

  /// An empty folder under the system's temporary folder.
  fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
      "zebar-pack-data-dirs-{}-{name}",
      std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
  }

  #[test]
  fn a_pack_without_a_record_keeps_its_data_under_its_id() {
    assert_eq!(PackDataDirs::default().dir_name("first"), "first");
  }

  #[test]
  fn a_renamed_pack_whose_data_stayed_keeps_the_folder_it_had() {
    let mut dirs = PackDataDirs::default();

    dirs.renamed("first", "third", "first");

    assert_eq!(dirs.dir_name("third"), "first");
  }

  #[test]
  fn a_renamed_pack_whose_data_moved_has_no_record() {
    let mut dirs = PackDataDirs::default();
    dirs.renamed("first", "third", "first");

    dirs.renamed("third", "fourth", "fourth");

    assert_eq!(dirs, PackDataDirs::default());
  }

  #[test]
  fn a_pack_renamed_back_to_its_folders_name_has_no_record() {
    let mut dirs = PackDataDirs::default();
    dirs.renamed("first", "third", "first");

    dirs.renamed("third", "first", "first");

    assert_eq!(dirs, PackDataDirs::default());
  }

  #[test]
  fn a_pack_renamed_twice_while_its_data_stays_keeps_the_first_folder() {
    let mut dirs = PackDataDirs::default();
    dirs.renamed("first", "third", "first");

    let dir_name = dirs.dir_name("third");
    dirs.renamed("third", "fourth", &dir_name);

    assert_eq!(dirs.dir_name("fourth"), "first");
    assert_eq!(dirs.dir_name("third"), "third");
  }

  #[test]
  fn a_pack_named_like_another_packs_folder_gets_a_folder_of_its_own() {
    let mut dirs = PackDataDirs::default();
    dirs.renamed("first", "third", "first");

    let dir_name = dirs.dir_name_to_open(
      "First",
      &live(&["first", "second", "third", "First"]),
      |_| false,
    );

    assert_eq!(dir_name, "First.own-1");
    assert_eq!(dirs.dir_name("First"), "First.own-1");
    assert_eq!(dirs.dir_name("third"), "first");
  }

  #[test]
  fn a_folder_of_its_own_is_one_that_is_not_in_use() {
    let mut dirs = PackDataDirs::default();
    dirs.renamed("first", "third", "first");

    let dir_name = dirs.dir_name_to_open(
      "first",
      &live(&["first", "second", "third", "First"]),
      |name| name == "first.own-1",
    );

    assert_eq!(dir_name, "first.own-2");
  }

  #[test]
  fn a_pack_whose_folder_no_other_pack_has_opens_it_without_a_record() {
    let mut dirs = PackDataDirs::default();
    dirs.renamed("first", "third", "first");

    assert_eq!(
      dirs.dir_name_to_open(
        "second",
        &live(&["first", "second", "third", "First"]),
        |_| false
      ),
      "second"
    );
    assert_eq!(
      dirs.dir_name_to_open(
        "third",
        &live(&["first", "second", "third", "First"]),
        |_| false
      ),
      "first"
    );
    assert!(!dirs.dir_names.contains_key("second"));
  }

  #[test]
  fn a_pack_that_is_not_there_does_not_keep_its_folder_from_another() {
    let mut dirs = PackDataDirs::default();
    dirs.renamed("first", "third", "first");

    let dir_name =
      dirs.dir_name_to_open("first", &live(&["first"]), |name| {
        name == "first"
      });

    assert_eq!(dir_name, "first");
    assert_eq!(dirs, PackDataDirs::default());
  }

  #[test]
  fn a_record_whose_folder_is_gone_gives_way_to_the_folder_of_the_id() {
    let mut dirs = PackDataDirs::default();
    dirs.renamed("first", "third", "first");

    let dir_name =
      dirs.dir_name_to_open("third", &live(&["third"]), |name| {
        name == "third"
      });

    assert_eq!(dir_name, "third");
    assert_eq!(dirs, PackDataDirs::default());
  }

  #[test]
  fn a_record_whose_folder_is_gone_stays_when_the_other_is_not_free() {
    let mut dirs = PackDataDirs::default();
    dirs.renamed("first", "third", "first");
    dirs.renamed("third2", "second", "third");

    let live = live(&["second", "third"]);

    assert_eq!(
      dirs.dir_name_to_open("third", &live, |name| name == "third"),
      "first"
    );
    assert_eq!(dirs.dir_name_to_open("third", &live, |_| false), "first");
  }

  #[test]
  fn a_deleted_pack_is_forgotten() {
    let mut dirs = PackDataDirs::default();
    dirs.renamed("first", "third", "first");

    dirs.forget("third");

    assert_eq!(dirs, PackDataDirs::default());
  }

  #[test]
  fn the_record_holds_after_it_is_written_and_read_again() {
    let cache_dir = scratch_dir("round-trip");
    let mut dirs = PackDataDirs::default();
    dirs.renamed("first", "third", "first");

    dirs.save(&cache_dir).unwrap();

    assert_eq!(PackDataDirs::load(&cache_dir), dirs);
    let _ = fs::remove_dir_all(&cache_dir);
  }

  #[test]
  fn a_record_that_is_missing_or_unreadable_is_an_empty_one() {
    let cache_dir = scratch_dir("unreadable");

    assert_eq!(PackDataDirs::load(&cache_dir), PackDataDirs::default());

    fs::write(cache_dir.join(RECORD_FILE_NAME), "not json").unwrap();

    assert_eq!(PackDataDirs::load(&cache_dir), PackDataDirs::default());
    let _ = fs::remove_dir_all(&cache_dir);
  }
}
