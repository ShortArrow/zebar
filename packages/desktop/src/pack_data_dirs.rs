use std::{
  collections::{HashMap, HashSet},
  fs,
  io::{self, Write},
  path::{Path, PathBuf},
  sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, MutexGuard, PoisonError,
  },
  time::Duration,
};

use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

/// Name of the file in a data folder that names the pack the folder
/// belongs to. The browser keeps its data in a folder beside it.
const MARK_FILE: &str = "zebar-pack.json";

/// The folders the packs keep their browser data (i.e. `localStorage`) in.
///
/// A folder belongs to the pack its mark names. A pack opens the folder
/// marked with its ID. Without one it opens the first of `<id>`,
/// `<id>.own-1`, `<id>.own-2`, ... that is there without a mark, else the
/// first that is not there, and marks it. So a folder that is marked for
/// another pack, or whose mark cannot be read, is never opened, marked or
/// moved for a pack, whether or not the other pack is loaded.
///
/// A mark that cannot be read now (it is in use, say) counts as it was
/// when it was last read or written since the start: only Zebar writes
/// marks. While there is a mark that could not be read since the start, a
/// folder that is opened without a mark stays without one: the unread
/// mark may name the pack that opens it, and the folder it is in is then
/// the pack's as soon as it can be read. The data of a renamed pack is
/// not moved either while that lasts. A mark that is broken stops
/// neither.
///
/// A mark counts only while the folder has the name it had when it was
/// marked, or is one of `<id>.own-1`, ... of the ID in the mark. A folder
/// that was renamed by hand, or by a version of Zebar that knows no marks,
/// is thus a folder without a mark: it belongs to the pack it is named
/// after.
///
/// Where names that differ only in case are one folder, packs whose IDs
/// differ only in case share their folder.
#[derive(Debug)]
pub struct PackDataDirs {
  cache_dir: PathBuf,

  /// Held while folders are looked up, marked or renamed.
  changing: Mutex<()>,

  /// Whether a mark, or the list of folders, could not be read since
  /// `changing` was last taken. What was looked up since then may be
  /// wrong, even if the mark can be read again.
  met_unread: AtomicBool,

  /// The marks as they were last read or written, by `folded` folder
  /// name.
  known_marks: Mutex<HashMap<String, Mark>>,

  /// Cloned into every `OpeningDir`, so that no folder is renamed between
  /// its lookup and the moment the browser holds it.
  opening: Arc<()>,
}

/// The data folder a widget is about to open. No data folder is renamed
/// until this is dropped, which is due once the widget's window exists.
#[derive(Debug)]
pub struct OpeningDir {
  pub path: PathBuf,
  _opening: Arc<()>,
}

/// What became of the browser data of a renamed pack.
#[derive(Debug, PartialEq)]
pub enum CacheMove {
  /// The data is now in the folder named after the new ID.
  Moved,

  /// The data belongs to the new ID, in a folder that could not be
  /// renamed yet.
  NameInUse,

  /// The data belongs to the new ID, in a folder that keeps its name
  /// because the folder named after the new ID is not this pack's.
  NameTaken,

  /// The pack had no data.
  NothingToMove,

  /// The ID of another pack differs only in case from the old or the new
  /// ID, so nothing was moved. Where such IDs name one folder, the data
  /// is the other pack's too.
  SharedWithAnotherPack,
}

/// What is written in `MARK_FILE`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Mark {
  /// The pack the folder belongs to.
  pack_id: String,

  /// The name of the folder when it was marked.
  dir_name: String,
}

impl Mark {
  /// Whether the mark counts in a folder of this name.
  fn counts_in(&self, dir_name: &str) -> bool {
    is_one_name(dir_name, &self.dir_name)
      || is_own_name(dir_name, &self.pack_id)
  }

  /// Whom a folder of this name with the mark belongs to.
  fn owner_in(&self, dir_name: &str) -> Owner {
    match self.counts_in(dir_name) {
      true => Owner::Pack(self.pack_id.clone()),
      false => Owner::Nobody,
    }
  }
}

/// Whom a folder belongs to.
#[derive(Debug, PartialEq)]
enum Owner {
  Pack(String),

  /// The folder has no mark, or one that does not count.
  Nobody,

  /// The mark is not one Zebar wrote, or the name is a file's.
  Broken,

  /// The mark could not be read since the start.
  Unread,
}

/// The same for all names that are one folder: on Windows and macOS, names
/// that differ only in case are.
fn folded(name: &str) -> String {
  match cfg!(any(target_os = "windows", target_os = "macos")) {
    true => name.to_lowercase(),
    false => name.to_string(),
  }
}

/// Whether both names are one folder.
fn is_one_name(a: &str, b: &str) -> bool {
  folded(a) == folded(b)
}

fn own_name(pack_id: &str, n: u32) -> String {
  format!("{pack_id}.own-{n}")
}

/// Whether `dir_name` is one of `<pack_id>.own-1`, `-2`, ...
fn is_own_name(dir_name: &str, pack_id: &str) -> bool {
  dir_name
    .rsplit_once(".own-")
    .and_then(|(_, n)| n.parse().ok())
    .is_some_and(|n| is_one_name(dir_name, &own_name(pack_id, n)))
}

/// Whether both paths exist and name one directory.
fn is_same_dir(a: &Path, b: &Path) -> bool {
  match (fs::canonicalize(a), fs::canonicalize(b)) {
    (Ok(a), Ok(b)) => a == b,
    _ => false,
  }
}

/// The folder a pack opens its data in, and how to put other data in its
/// place by hand.
#[derive(Clone, Debug, PartialEq)]
pub struct DirToOpen {
  pub path: PathBuf,

  /// A free name for a folder whose mark does not count, once `path` is
  /// moved away. The pack opens it if no other folder is the pack's then.
  pub name_for_data: String,
}

impl PackDataDirs {
  pub fn new(cache_dir: &Path) -> Self {
    Self {
      cache_dir: cache_dir.to_path_buf(),
      changing: Mutex::new(()),
      met_unread: AtomicBool::new(false),
      known_marks: Mutex::default(),
      opening: Arc::new(()),
    }
  }

  /// Returns the folder the pack opens its data in, marked for the pack.
  ///
  /// A folder that cannot be marked is returned all the same: it has no
  /// mark, so it is the one the pack gets the next time too.
  pub fn open(&self, pack_id: &str) -> OpeningDir {
    let _changing = self.lock();
    let dir_name = self.dir_name_to_open(pack_id);
    let path = self.cache_dir.join(&dir_name);

    if !is_one_name(&dir_name, pack_id) {
      info!(
        "Pack {} keeps its browser data in the folder {}.",
        pack_id, dir_name
      );
    }

    if self.owner(&dir_name) == Owner::Nobody && !self.has_unread_mark() {
      let marked = fs::create_dir_all(&path)
        .and_then(|_| self.write_mark(&dir_name, pack_id));

      if let Err(err) = marked {
        error!(
          "Could not mark the browser data folder {} for pack {}: {}",
          dir_name, pack_id, err
        );
      }
    }

    OpeningDir {
      path,
      _opening: self.opening.clone(),
    }
  }

  /// Returns the folder the pack would open its data in.
  pub fn dir_to_open(&self, pack_id: &str) -> DirToOpen {
    let _changing = self.lock();
    let dir_name = self.dir_name_to_open(pack_id);

    let name_for_data = Self::names_of(pack_id)
      .find(|name| is_one_name(name, &dir_name) || !self.exists(name))
      .expect("a folder name that is free");

    DirToOpen {
      path: self.cache_dir.join(dir_name),
      name_for_data,
    }
  }

  /// Returns the folder to tell the user of when the pack's data could not
  /// follow a rename: the one the pack opens. If that one is not marked
  /// for the pack and the folder named after the pack has an unread mark,
  /// it is the latter, where the pack's data most likely is.
  pub fn dir_to_tell_of(&self, pack_id: &str) -> PathBuf {
    let _changing = self.lock();
    let dir_name = self.dir_name_to_open(pack_id);

    let is_marked = matches!(self.owner(&dir_name), Owner::Pack(_));
    let is_unread = self.owner(pack_id) == Owner::Unread;

    self.cache_dir.join(match !is_marked && is_unread {
      true => pack_id,
      false => &dir_name,
    })
  }

  /// Returns the name of the folder that holds the pack's data, if any.
  /// It is an error while there is an unread mark, which may name the
  /// pack.
  pub fn dir_name(&self, pack_id: &str) -> io::Result<Option<String>> {
    let _changing = self.lock();
    let dir_name = self.dir_name_to_open(pack_id);
    self.check_marks()?;

    Ok(Some(dir_name).filter(|name| self.exists(name)))
  }

  /// Gives the folder `from`, which held the data of the pack `old_id`,
  /// to `new_id`, the pack's ID after its rename, without renaming the
  /// folder. `move_to_new_id` says what else happens.
  pub fn hand_over(
    &self,
    from: Option<&str>,
    old_id: &str,
    new_id: &str,
    live_pack_ids: &[String],
  ) -> io::Result<()> {
    let _changing = self.lock();

    if Self::is_shared(old_id, new_id, live_pack_ids) {
      return Ok(());
    }

    self.set_leftovers_aside(from, new_id)?;
    self.check_marks()?;
    from.map_or(Ok(()), |from| self.give(from, new_id))
  }

  /// Gives the folder `from`, which held the data of the pack `old_id`,
  /// to `new_id`, the pack's ID after its rename, and names it `new_id`.
  ///
  /// The folder is marked before it is renamed, so the data is the
  /// pack's from then on whether or not the folder can be renamed. A
  /// folder that can be renamed but not marked is the pack's by its name.
  /// It is an error, and the folder is as it was, when neither works.
  ///
  /// Data that was left under `new_id` is set aside, not deleted, so that
  /// the renamed pack opens with its own data or with none. No pack owns
  /// such data: `live_pack_ids`, the IDs of all packs after the rename,
  /// held no `new_id` before it.
  ///
  /// Nothing is moved if the ID of another pack differs only in case from
  /// `old_id` or `new_id`: where such IDs name one folder, that folder is
  /// the other pack's too.
  ///
  /// Folders the pack leaves under `old_id`, which it got while the mark
  /// of its data was unread, are then set aside too, so that a new pack
  /// with that ID does not open them.
  pub fn move_to_new_id(
    &self,
    from: Option<&str>,
    old_id: &str,
    new_id: &str,
    live_pack_ids: &[String],
  ) -> io::Result<CacheMove> {
    let _changing = self.lock();

    if Self::is_shared(old_id, new_id, live_pack_ids) {
      return Ok(CacheMove::SharedWithAnotherPack);
    }

    let moved = self.move_unshared(from, new_id)?;

    if is_one_name(old_id, new_id) {
      return Ok(moved);
    }

    if let Err(err) = self.set_leftovers_aside(from, old_id) {
      warn!(
        "Could not set aside what pack {} leaves under its old ID: {}",
        new_id, err
      );
    }

    Ok(moved)
  }

  /// `move_to_new_id` for data that no other pack shares.
  fn move_unshared(
    &self,
    from: Option<&str>,
    new_id: &str,
  ) -> io::Result<CacheMove> {
    self.set_leftovers_aside(from, new_id)?;
    self.check_marks()?;

    let Some(from) = from else {
      return Ok(CacheMove::NothingToMove);
    };

    let marked = self.give(from, new_id);

    if from == new_id {
      return marked.map(|_| CacheMove::Moved);
    }

    let (old_dir, new_dir) =
      (self.cache_dir.join(from), self.cache_dir.join(new_id));

    if self.exists(new_id) && !is_same_dir(&old_dir, &new_dir) {
      marked?;
      return self.kept(from, new_id, CacheMove::NameTaken);
    }

    // Under its new name, a folder whose mark is still the old one must
    // not count as the old pack's.
    let is_new_packs_by_name = match self.owner_as(from, new_id) {
      Owner::Pack(id) => is_one_name(&id, new_id),
      Owner::Nobody => true,
      Owner::Broken | Owner::Unread => false,
    };

    let renamed = match is_new_packs_by_name {
      true => self.rename(from, new_id),
      false => Err(io::Error::other("the folder's mark cannot be read")),
    };

    match (marked, renamed) {
      (_, Ok(())) => {
        self.refresh_mark(new_id, new_id);
        Ok(CacheMove::Moved)
      }
      (Ok(()), Err(_)) => self.kept(from, new_id, CacheMove::NameInUse),
      (Err(err), Err(_)) => Err(err),
    }
  }

  /// Returns `outcome` if the pack opens the folder `from`. A folder that
  /// is not directly in `cache_dir`, or that the system spells otherwise
  /// than the pack's ID, is not found by its mark under another ID.
  fn kept(
    &self,
    from: &str,
    pack_id: &str,
    outcome: CacheMove,
  ) -> io::Result<CacheMove> {
    match self.dir_name_to_open(pack_id) == from {
      true => Ok(outcome),
      false => Err(io::Error::other("its mark does not lead to it")),
    }
  }

  /// Waits until every mark can be read, for up to `attempts` times
  /// `pause`. A mark that was read once counts from then on.
  ///
  /// To be called before any widget opens.
  pub fn wait_for_marks(&self, attempts: u32, pause: Duration) {
    for _ in 0..attempts {
      let is_unread = {
        let _changing = self.lock();
        self.has_unread_mark()
      };

      if !is_unread {
        return;
      }

      std::thread::sleep(pause);
    }
  }

  /// Names every folder after the pack its mark names, where that name is
  /// free, so that versions of Zebar that know no marks find the data
  /// too. Folders that swap names pass through an `.own-N` name.
  ///
  /// To be called before any widget opens.
  pub fn name_after_packs(&self) {
    let _changing = self.lock();
    let mut stuck = HashSet::new();

    loop {
      let misnamed = self
        .marked_dirs()
        .into_iter()
        .filter(|(name, id)| {
          !is_one_name(name, id) && !stuck.contains(name)
        })
        .collect::<Vec<_>>();

      let next = misnamed
        .iter()
        .find(|(_, id)| !self.exists(id))
        .map(|(name, id)| (name, id, id.clone()))
        .or_else(|| {
          misnamed
            .iter()
            .find(|(name, _)| Self::is_in_loop(name, &misnamed))
            .map(|(name, id)| (name, id, self.unused_own_name(id)))
        });

      let Some((name, id, new_name)) = next else {
        return;
      };

      match self.rename(name, &new_name) {
        Ok(()) => {
          info!("Browser data folder {} is now {}.", name, new_name);
          self.refresh_mark(&new_name, id);
        }
        Err(err) => {
          warn!(
            "Browser data of pack {} stays in the folder {}: {}",
            id, name, err
          );
          stuck.insert(name.clone());
        }
      }
    }
  }

  /// Whether the names the folders in `misnamed` are to get lead from the
  /// folder `start` back to it.
  fn is_in_loop(start: &str, misnamed: &[(String, String)]) -> bool {
    let mut name = start;

    for _ in misnamed {
      let Some((_, id)) = misnamed.iter().find(|(n, _)| n == name) else {
        return false;
      };

      if is_one_name(id, start) {
        return true;
      }

      name = match misnamed.iter().find(|(n, _)| is_one_name(n, id)) {
        Some((next, _)) => next,
        None => return false,
      };
    }

    false
  }

  fn lock(&self) -> MutexGuard<'_, ()> {
    let changing =
      self.changing.lock().unwrap_or_else(PoisonError::into_inner);

    self.met_unread.store(false, Ordering::Relaxed);
    changing
  }

  /// The names of folders that are the pack's without a mark that counts.
  fn names_of(pack_id: &str) -> impl Iterator<Item = String> + '_ {
    std::iter::once(pack_id.to_string())
      .chain((1u32..).map(move |n| own_name(pack_id, n)))
  }

  fn exists(&self, dir_name: &str) -> bool {
    self.cache_dir.join(dir_name).exists()
  }

  fn dir_name_to_open(&self, pack_id: &str) -> String {
    let marked = self
      .marked_dirs()
      .into_iter()
      .filter(|(_, id)| is_one_name(id, pack_id))
      .map(|(name, _)| name)
      .collect::<Vec<_>>();

    marked
      .iter()
      .find(|name| is_one_name(name, pack_id))
      .or(marked.first())
      .cloned()
      .or_else(|| {
        self.dir_names().into_iter().find(|name| {
          (is_one_name(name, pack_id) || is_own_name(name, pack_id))
            && self.owner(name) == Owner::Nobody
        })
      })
      .unwrap_or_else(|| {
        Self::names_of(pack_id)
          .find(|name| match self.owner(name) {
            // Not found above when the ID is a path or a name the system
            // spells otherwise.
            Owner::Pack(id) => is_one_name(&id, pack_id),
            Owner::Nobody => true,
            Owner::Broken | Owner::Unread => false,
          })
          .expect("a folder name that is not another pack's")
      })
  }

  /// Returns the names of all folders, sorted, and forgets the marks of
  /// folders that are gone.
  fn dir_names(&self) -> Vec<String> {
    self
      .known_marks()
      .retain(|name, _| self.cache_dir.join(name).is_dir());

    let entries = fs::read_dir(&self.cache_dir);

    if entries.is_err() {
      self.met_unread.store(true, Ordering::Relaxed);
    }

    let mut names = entries
      .into_iter()
      .flatten()
      .flatten()
      .filter(|entry| entry.path().is_dir())
      .filter_map(|entry| entry.file_name().into_string().ok())
      .collect::<Vec<_>>();

    names.sort();
    names
  }

  /// Returns the name of every folder whose mark counts, sorted, with the
  /// ID of the pack it belongs to.
  fn marked_dirs(&self) -> Vec<(String, String)> {
    self
      .dir_names()
      .into_iter()
      .filter_map(|name| match self.owner(&name) {
        Owner::Pack(id) => Some((name, id)),
        _ => None,
      })
      .collect()
  }

  fn owner(&self, dir_name: &str) -> Owner {
    self.owner_as(dir_name, dir_name)
  }

  /// Returns whom the folder `dir_name` would belong to if it were named
  /// `new_name`.
  fn owner_as(&self, dir_name: &str, new_name: &str) -> Owner {
    let dir = self.cache_dir.join(dir_name);

    if !dir.is_dir() {
      return match dir.exists() {
        true => Owner::Broken,
        false => Owner::Nobody,
      };
    }

    let mark = match fs::read(dir.join(MARK_FILE)) {
      Ok(mark) => serde_json::from_slice::<Mark>(&mark),
      Err(err) if err.kind() == io::ErrorKind::NotFound => {
        self.set_known_mark(dir_name, None);
        return Owner::Nobody;
      }
      Err(err) => {
        if let Some(mark) = self.known_marks().get(&folded(dir_name)) {
          return mark.owner_in(new_name);
        }

        error!(
          "Could not read which pack the browser data folder {} belongs \
           to, so no pack opens it for now: {}",
          dir_name, err
        );
        self.met_unread.store(true, Ordering::Relaxed);
        return Owner::Unread;
      }
    };

    self.set_known_mark(dir_name, mark.as_ref().ok().cloned());

    match mark {
      Ok(mark) => mark.owner_in(new_name),
      Err(err) => {
        error!(
          "The browser data folder {} does not say which pack it belongs \
           to, so no pack opens it: {}",
          dir_name, err
        );
        Owner::Broken
      }
    }
  }

  fn known_marks(&self) -> MutexGuard<'_, HashMap<String, Mark>> {
    self
      .known_marks
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
  }

  fn set_known_mark(&self, dir_name: &str, mark: Option<Mark>) {
    let mut known_marks = self.known_marks();

    match mark {
      Some(mark) => known_marks.insert(folded(dir_name), mark),
      None => known_marks.remove(&folded(dir_name)),
    };
  }

  /// Whether there is an unread mark, or was one since `changing` was
  /// taken, or the list of folders could not be read.
  fn has_unread_mark(&self) -> bool {
    self.marked_dirs();
    self.met_unread.load(Ordering::Relaxed)
  }

  fn check_marks(&self) -> io::Result<()> {
    match self.has_unread_mark() {
      true => Err(io::Error::other(
        "which pack a browser data folder belongs to cannot be read",
      )),
      false => Ok(()),
    }
  }

  /// Marks the folder for the pack if its mark does not name the pack.
  fn give(&self, dir_name: &str, pack_id: &str) -> io::Result<()> {
    match self.owner(dir_name) == Owner::Pack(pack_id.to_string()) {
      true => Ok(()),
      false => self.write_mark(dir_name, pack_id),
    }
  }

  /// Marks the folder for the pack. The mark is replaced as a whole, so
  /// it is the old one or the new one if the app or the PC stops.
  fn write_mark(&self, dir_name: &str, pack_id: &str) -> io::Result<()> {
    let path = self.cache_dir.join(dir_name).join(MARK_FILE);
    let new_path = path.with_extension("json.new");

    let mark = Mark {
      pack_id: pack_id.to_string(),
      dir_name: dir_name.to_string(),
    };

    let mut file = fs::File::create(&new_path)?;
    file.write_all(&serde_json::to_vec(&mark)?)?;
    file.sync_all()?;
    drop(file);

    fs::rename(new_path, path)?;
    self.set_known_mark(dir_name, Some(mark));
    Ok(())
  }

  /// Writes the mark of a folder that was renamed to a name its old mark
  /// allows. A failure leaves the old mark, which still counts.
  fn refresh_mark(&self, dir_name: &str, pack_id: &str) {
    if let Err(err) = self.write_mark(dir_name, pack_id) {
      warn!(
        "Could not renew the mark of the browser data folder {}: {}",
        dir_name, err
      );
    }
  }

  /// Renames a folder, unless a widget is about to open one.
  fn rename(&self, dir_name: &str, new_name: &str) -> io::Result<()> {
    if Arc::strong_count(&self.opening) > 1 {
      return Err(io::Error::other("a widget is opening"));
    }

    fs::rename(
      self.cache_dir.join(dir_name),
      self.cache_dir.join(new_name),
    )?;

    let mark = self.known_marks().remove(&folded(dir_name));
    self.set_known_mark(new_name, mark);
    Ok(())
  }

  /// Sets aside every folder but `from` that a pack `id` would open. No
  /// pack has that ID any more, or it has only just got it. A folder that
  /// is in use is marked as set aside, so that `name_after_packs`
  /// renames it later.
  fn set_leftovers_aside(
    &self,
    from: Option<&str>,
    id: &str,
  ) -> io::Result<()> {
    for name in self.dir_names() {
      let is_leftover = match self.owner(&name) {
        Owner::Pack(owner) => is_one_name(&owner, id),
        Owner::Nobody => is_one_name(&name, id) || is_own_name(&name, id),
        Owner::Broken | Owner::Unread => false,
      };

      if is_leftover && !from.is_some_and(|from| is_one_name(from, &name))
      {
        let aside = self.unused_set_aside_name(id);

        self
          .rename(&name, &aside)
          .or_else(|_| self.write_mark(&name, &aside))?;
      }
    }

    Ok(())
  }

  fn is_shared(
    old_id: &str,
    new_id: &str,
    live_pack_ids: &[String],
  ) -> bool {
    // The renamed pack itself is in `live_pack_ids` as `new_id`.
    live_pack_ids.iter().any(|id| {
      let id_folded = id.to_lowercase();

      id != new_id
        && (id_folded == new_id.to_lowercase()
          || id_folded == old_id.to_lowercase())
    })
  }

  /// Returns the first of `<pack_id>.set-aside-1`, `-2`, ... that is not
  /// there and that no folder is marked to get later.
  fn unused_set_aside_name(&self, pack_id: &str) -> String {
    let marked_dirs = self.marked_dirs();

    (1u32..)
      .map(|n| format!("{pack_id}.set-aside-{n}"))
      .find(|name| {
        !self.exists(name)
          && !marked_dirs.iter().any(|(_, id)| is_one_name(id, name))
      })
      .expect("an unused folder name")
  }

  /// Returns the first of `<pack_id>.own-1`, `-2`, ... that is not there.
  fn unused_own_name(&self, pack_id: &str) -> String {
    (1u32..)
      .map(|n| own_name(pack_id, n))
      .find(|name| !self.exists(name))
      .expect("an unused folder name")
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The data folders of one test, in an empty folder.
  fn scratch(name: &str) -> PackDataDirs {
    let dir = std::env::temp_dir().join(format!(
      "zebar-pack-data-dirs-{}-{}",
      std::process::id(),
      name
    ));

    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    PackDataDirs::new(&dir)
  }

  /// The same folders after a restart of the app.
  fn restarted(dirs: &PackDataDirs) -> PackDataDirs {
    let dirs = PackDataDirs::new(&dirs.cache_dir);
    dirs.name_after_packs();
    dirs
  }

  /// Opens a widget of the pack, which writes `data`.
  fn open_and_write(dirs: &PackDataDirs, pack_id: &str, data: &str) {
    let dir = dirs.open(pack_id);
    fs::create_dir_all(&dir.path).unwrap();
    fs::write(dir.path.join("data"), data).unwrap();
  }

  /// Opens a widget of the pack and returns the data it finds.
  fn open_and_read(dirs: &PackDataDirs, pack_id: &str) -> Option<String> {
    fs::read_to_string(dirs.open(pack_id).path.join("data")).ok()
  }

  /// Writes a folder as versions of Zebar that know no marks leave it.
  fn write_unmarked(dirs: &PackDataDirs, dir_name: &str, data: &str) {
    let dir = dirs.cache_dir.join(dir_name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("data"), data).unwrap();
  }

  fn mark_path(dirs: &PackDataDirs, dir_name: &str) -> PathBuf {
    dirs.cache_dir.join(dir_name).join(MARK_FILE)
  }

  fn rename_pack(
    dirs: &PackDataDirs,
    old_id: &str,
    new_id: &str,
  ) -> io::Result<CacheMove> {
    let from = dirs.dir_name(old_id)?;

    dirs.move_to_new_id(
      from.as_deref(),
      old_id,
      new_id,
      &[new_id.to_string()],
    )
  }

  /// Renames the pack while no folder can be renamed.
  fn rename_pack_in_use(dirs: &PackDataDirs, old_id: &str, new_id: &str) {
    let from = dirs.dir_name(old_id).unwrap();
    let _in_use = dirs.opening.clone();

    let moved = dirs.move_to_new_id(
      from.as_deref(),
      old_id,
      new_id,
      &[new_id.to_string()],
    );

    assert!(moved.is_ok());
  }

  #[test]
  fn data_whose_folder_cannot_be_renamed_opens_under_the_new_id() {
    let dirs = scratch("in-use");
    open_and_write(&dirs, "first", "own");

    rename_pack_in_use(&dirs, "first", "third");

    assert!(dirs.cache_dir.join("first").exists());
    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
  }

  #[test]
  fn data_whose_folder_was_not_renamed_opens_after_a_restart() {
    let dirs = scratch("in-use-restart");
    open_and_write(&dirs, "first", "own");
    rename_pack_in_use(&dirs, "first", "third");

    let dirs = PackDataDirs::new(&dirs.cache_dir);

    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
  }

  #[test]
  fn folder_that_was_not_renamed_is_renamed_at_the_next_start() {
    let dirs = scratch("restart-renames");
    open_and_write(&dirs, "first", "own");
    rename_pack_in_use(&dirs, "first", "third");

    let dirs = restarted(&dirs);

    assert_eq!(dirs.dir_names(), vec!["third"]);
    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
  }

  #[test]
  fn new_pack_under_the_old_id_does_not_open_the_renamed_packs_data() {
    let dirs = scratch("new-under-old");
    open_and_write(&dirs, "first", "own");
    rename_pack_in_use(&dirs, "first", "third");

    assert_eq!(open_and_read(&dirs, "first"), None);
    open_and_write(&dirs, "first", "new pack");

    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
    assert_eq!(open_and_read(&dirs, "first").as_deref(), Some("new pack"));
  }

  #[test]
  fn pack_renamed_to_the_old_id_does_not_open_the_renamed_packs_data() {
    let dirs = scratch("renamed-to-old");
    open_and_write(&dirs, "first", "own");
    open_and_write(&dirs, "second", "other");
    rename_pack_in_use(&dirs, "first", "third");

    let moved = rename_pack(&dirs, "second", "first").unwrap();

    assert_eq!(moved, CacheMove::NameTaken);
    assert_eq!(open_and_read(&dirs, "first").as_deref(), Some("other"));
    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
  }

  #[test]
  fn unopened_pack_under_the_old_id_does_not_take_the_data_along() {
    let dirs = scratch("unopened-under-old");
    open_and_write(&dirs, "first", "own");
    rename_pack_in_use(&dirs, "first", "third");

    let moved = rename_pack(&dirs, "first", "fourth").unwrap();

    assert_eq!(moved, CacheMove::NothingToMove);
    assert_eq!(open_and_read(&dirs, "fourth"), None);
    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
  }

  #[test]
  fn folder_whose_mark_cannot_be_read_is_not_opened_or_changed() {
    let dirs = scratch("unreadable");
    open_and_write(&dirs, "first", "own");
    fs::write(mark_path(&dirs, "first"), "{\"packId\":").unwrap();

    assert_eq!(open_and_read(&dirs, "first"), None);
    open_and_write(&dirs, "first", "fresh");
    rename_pack(&dirs, "second", "first").unwrap();
    let dirs = restarted(&dirs);

    assert_eq!(
      fs::read_to_string(dirs.cache_dir.join("first").join("data")).ok(),
      Some("own".to_string())
    );
    assert_eq!(
      fs::read_to_string(mark_path(&dirs, "first")).ok(),
      Some("{\"packId\":".to_string())
    );
  }

  #[test]
  fn pack_beside_an_unreadable_mark_keeps_the_one_folder_it_got() {
    let dirs = scratch("unreadable-again");
    open_and_write(&dirs, "first", "own");
    fs::write(mark_path(&dirs, "first"), "").unwrap();
    open_and_write(&dirs, "first", "fresh");

    let dirs = restarted(&dirs);

    assert_eq!(open_and_read(&dirs, "first").as_deref(), Some("fresh"));
    assert_eq!(dirs.dir_names(), vec!["first", "first.own-1"]);
  }

  #[test]
  fn folder_that_can_be_renamed_but_not_marked_is_the_packs_by_name() {
    let dirs = scratch("unmarkable");
    open_and_write(&dirs, "first", "own");
    block_marking(&dirs, "first");

    let moved = rename_pack(&dirs, "first", "third").unwrap();

    assert_eq!(moved, CacheMove::Moved);
    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
  }

  #[test]
  fn data_that_can_be_neither_marked_nor_renamed_is_left_as_it_was() {
    let dirs = scratch("unmarkable-in-use");
    open_and_write(&dirs, "first", "own");
    block_marking(&dirs, "first");
    let from = dirs.dir_name("first").unwrap();
    let in_use = dirs.opening.clone();

    let moved = dirs.move_to_new_id(
      from.as_deref(),
      "first",
      "third",
      &["third".to_string()],
    );
    drop(in_use);

    assert!(moved.is_err());
    assert_eq!(open_and_read(&dirs, "third"), None);
    assert_eq!(
      fs::read_to_string(dirs.cache_dir.join("first").join("data")).ok(),
      Some("own".to_string())
    );
  }

  #[test]
  fn folder_whose_old_mark_would_still_count_is_not_renamed_unmarked() {
    let dirs = scratch("old-mark-counts");
    write_unmarked(&dirs, "first", "own");
    let mark = "{\"packId\":\"first\",\"dirName\":\"third\"}";
    fs::write(mark_path(&dirs, "first"), mark).unwrap();
    block_marking(&dirs, "first");

    assert!(rename_pack(&dirs, "first", "third").is_err());
    assert_eq!(dirs.dir_names(), vec!["first"]);
  }

  /// Makes `write_mark` fail in the folder, whose mark stays readable.
  fn block_marking(dirs: &PackDataDirs, dir_name: &str) {
    fs::create_dir(
      dirs
        .cache_dir
        .join(dir_name)
        .join(format!("{MARK_FILE}.new")),
    )
    .unwrap();
  }

  #[test]
  fn fresh_folder_that_cannot_be_marked_is_the_same_one_next_time() {
    let dirs = scratch("fresh-unmarkable");
    open_and_write(&dirs, "first", "own");
    rename_pack_in_use(&dirs, "first", "third");
    write_unmarked(&dirs, "first.own-1", "new pack");
    block_marking(&dirs, "first.own-1");

    for _ in 0..2 {
      assert_eq!(
        open_and_read(&dirs, "first").as_deref(),
        Some("new pack")
      );
    }

    assert_eq!(dirs.dir_names(), vec!["first", "first.own-1"]);
  }

  #[test]
  fn data_from_before_there_were_marks_opens_and_gets_a_mark() {
    let dirs = scratch("legacy");
    write_unmarked(&dirs, "first", "own");

    assert_eq!(open_and_read(&dirs, "first").as_deref(), Some("own"));
    assert_eq!(dirs.owner("first"), Owner::Pack("first".to_string()));
  }

  #[test]
  fn folder_renamed_without_its_mark_belongs_to_its_new_name() {
    let dirs = scratch("renamed-by-hand");
    open_and_write(&dirs, "first", "own");
    fs::rename(dirs.cache_dir.join("first"), dirs.cache_dir.join("third"))
      .unwrap();

    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
    assert_eq!(open_and_read(&dirs, "first"), None);
  }

  #[test]
  fn moved_folder_that_an_older_version_renames_back_is_the_old_packs() {
    let dirs = scratch("renamed-back");
    open_and_write(&dirs, "first", "own");
    rename_pack(&dirs, "first", "third").unwrap();
    fs::rename(dirs.cache_dir.join("third"), dirs.cache_dir.join("first"))
      .unwrap();

    assert_eq!(open_and_read(&dirs, "first").as_deref(), Some("own"));
  }

  #[test]
  fn data_left_marked_for_the_new_id_is_set_aside() {
    let dirs = scratch("leftover-marked");
    open_and_write(&dirs, "first", "own");
    open_and_write(&dirs, "second", "deleted pack");
    rename_pack_in_use(&dirs, "second", "third");

    rename_pack(&dirs, "first", "third").unwrap();

    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
    assert_eq!(dirs.dir_names(), vec!["third", "third.set-aside-1"]);
  }

  #[test]
  fn data_under_the_new_id_that_is_in_use_is_not_the_renamed_packs() {
    let dirs = scratch("leftover-in-use");
    open_and_write(&dirs, "first", "own");
    open_and_write(&dirs, "third", "deleted pack");

    rename_pack_in_use(&dirs, "first", "third");

    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));

    let dirs = restarted(&dirs);

    assert_eq!(dirs.dir_names(), vec!["third", "third.set-aside-1"]);
    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
  }

  #[test]
  fn pack_whose_id_is_a_path_keeps_its_folder() {
    let dirs = scratch("nested");
    open_and_write(&dirs, "author/first", "own");

    assert_eq!(
      open_and_read(&dirs, "author/first").as_deref(),
      Some("own")
    );
  }

  /// On Windows, a folder made as `first.` is named `first`.
  #[cfg(target_os = "windows")]
  #[test]
  fn pack_whose_id_ends_in_a_dot_keeps_its_folder() {
    let dirs = scratch("dot");
    open_and_write(&dirs, "first.", "own");

    assert_eq!(open_and_read(&dirs, "first.").as_deref(), Some("own"));
  }

  #[test]
  fn data_already_marked_for_the_new_id_needs_no_second_mark() {
    let dirs = scratch("marked-once");
    open_and_write(&dirs, "first", "own");
    rename_pack_in_use(&dirs, "first", "third");
    block_marking(&dirs, "first");
    let _in_use = dirs.opening.clone();

    let moved = dirs.move_to_new_id(
      Some("first"),
      "first",
      "third",
      &["third".to_string()],
    );

    assert_eq!(moved.unwrap(), CacheMove::NameInUse);
  }

  #[test]
  fn data_whose_mark_could_not_be_read_for_a_while_is_found_again() {
    let dirs = scratch("unreadable-for-a-while");
    open_and_write(&dirs, "first", "own");
    rename_pack_in_use(&dirs, "first", "third");

    hide_mark(&dirs, "first");
    let dirs = restarted(&dirs);
    open_and_write(&dirs, "third", "fresh");
    show_mark(&dirs, "first");

    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
  }

  /// Makes the mark of the folder unreadable until `show_mark`.
  fn hide_mark(dirs: &PackDataDirs, dir_name: &str) {
    let path = mark_path(dirs, dir_name);
    fs::rename(&path, path.with_extension("hidden")).unwrap();
    fs::create_dir(path).unwrap();
  }

  fn show_mark(dirs: &PackDataDirs, dir_name: &str) {
    let path = mark_path(dirs, dir_name);
    fs::remove_dir(&path).unwrap();
    fs::rename(path.with_extension("hidden"), path).unwrap();
  }

  #[test]
  fn mark_that_was_read_before_counts_while_it_cannot_be_read() {
    let dirs = scratch("read-before");
    open_and_write(&dirs, "first", "own");
    rename_pack_in_use(&dirs, "first", "third");
    hide_mark(&dirs, "first");

    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
    assert_eq!(open_and_read(&dirs, "first"), None);
  }

  #[test]
  fn pack_is_renamed_while_a_mark_that_was_read_before_cannot_be_read() {
    let dirs = scratch("rename-beside-read-before");
    open_and_write(&dirs, "first", "own");
    open_and_write(&dirs, "second", "other");
    hide_mark(&dirs, "second");

    let moved = rename_pack(&dirs, "first", "third").unwrap();

    assert_eq!(moved, CacheMove::Moved);
    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
  }

  #[test]
  fn folder_whose_mark_was_read_before_is_the_packs_after_its_rename() {
    let dirs = scratch("rename-read-before");
    open_and_write(&dirs, "first", "own");
    hide_mark(&dirs, "first");

    let moved = rename_pack(&dirs, "first", "third").unwrap();

    assert_eq!(moved, CacheMove::Moved);
    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
  }

  #[test]
  fn mark_that_was_read_before_does_not_outlive_its_folder() {
    let dirs = scratch("read-before-gone");
    open_and_write(&dirs, "first", "own");
    rename_pack_in_use(&dirs, "first", "third");
    fs::remove_dir_all(dirs.cache_dir.join("first")).unwrap();
    assert_eq!(open_and_read(&dirs, "third"), None);
    write_unmarked(&dirs, "first", "unknown");
    fs::create_dir(mark_path(&dirs, "first")).unwrap();

    assert_eq!(dirs.owner("first"), Owner::Unread);
  }

  #[test]
  fn mark_that_was_read_before_does_not_outlive_its_removal_or_damage() {
    let dirs = scratch("read-before-changed");
    open_and_write(&dirs, "first", "own");
    open_and_write(&dirs, "second", "other");
    fs::remove_file(mark_path(&dirs, "first")).unwrap();
    fs::write(mark_path(&dirs, "second"), "").unwrap();
    assert_eq!(dirs.owner("first"), Owner::Nobody);
    assert_eq!(dirs.owner("second"), Owner::Broken);

    fs::create_dir(mark_path(&dirs, "first")).unwrap();
    hide_mark(&dirs, "second");

    assert_eq!(dirs.owner("first"), Owner::Unread);
    assert_eq!(dirs.owner("second"), Owner::Unread);
  }

  #[test]
  fn folder_with_the_packs_name_and_an_unread_mark_is_told_of() {
    let dirs = scratch("told-unread");
    open_and_write(&dirs, "first", "own");
    hide_mark(&dirs, "first");
    let dirs = restarted(&dirs);
    open_and_write(&dirs, "first", "fresh");

    assert_eq!(dirs.dir_to_tell_of("first"), dirs.cache_dir.join("first"));
  }

  #[test]
  fn folder_the_pack_opens_is_told_of_when_its_mark_can_be_read() {
    let dirs = scratch("told-read");
    open_and_write(&dirs, "first", "own");
    rename_pack_in_use(&dirs, "first", "third");
    open_and_write(&dirs, "first", "new pack");

    assert_eq!(dirs.dir_to_tell_of("third"), dirs.cache_dir.join("first"));
    assert_eq!(
      dirs.dir_to_tell_of("first"),
      dirs.cache_dir.join("first.own-1")
    );
  }

  #[test]
  fn new_pack_does_not_open_what_a_renamed_pack_saved_beside_its_data() {
    let dirs = scratch("beside-its-data");
    open_and_write(&dirs, "first", "own");
    hide_mark(&dirs, "first");
    let dirs = restarted(&dirs);
    open_and_write(&dirs, "first", "fresh");
    show_mark(&dirs, "first");

    rename_pack(&dirs, "first", "third").unwrap();

    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
    assert_eq!(open_and_read(&dirs, "first"), None);
  }

  #[test]
  fn folder_marked_for_the_pack_is_told_of_beside_an_unread_one() {
    let dirs = scratch("told-marked");
    open_and_write(&dirs, "first", "own");
    rename_pack_in_use(&dirs, "first", "third");
    open_and_write(&dirs, "first", "new pack");
    hide_mark(&dirs, "first");
    let dirs = restarted(&dirs);

    assert_eq!(
      dirs.dir_to_tell_of("first"),
      dirs.cache_dir.join("first.own-1")
    );
  }

  #[test]
  fn extra_folder_that_cannot_be_set_aside_does_not_stop_the_move() {
    let dirs = scratch("extra-stuck");
    open_and_write(&dirs, "first", "own");
    write_unmarked(&dirs, "first.own-1", "fresh");
    block_marking(&dirs, "first.own-1");
    let from = dirs.dir_name("first").unwrap();
    let _in_use = dirs.opening.clone();

    let moved = dirs.move_to_new_id(
      from.as_deref(),
      "first",
      "third",
      &["third".to_string()],
    );

    assert_eq!(moved.unwrap(), CacheMove::NameInUse);
  }

  #[test]
  fn mark_that_can_be_read_soon_after_the_start_is_waited_for() {
    let dirs = scratch("waited-for");
    open_and_write(&dirs, "first", "own");
    hide_mark(&dirs, "first");
    let dirs = PackDataDirs::new(&dirs.cache_dir);

    std::thread::scope(|scope| {
      scope.spawn(|| {
        std::thread::sleep(Duration::from_millis(200));
        // `show_mark` leaves the folder without a mark for a moment.
        let _not_looked_at = dirs.lock();
        show_mark(&dirs, "first");
      });
      dirs.wait_for_marks(200, Duration::from_millis(20));
    });

    assert_eq!(
      dirs.known_marks().get("first").map(|m| m.pack_id.clone()),
      Some("first".to_string())
    );
  }

  #[test]
  fn mark_that_stays_unreadable_is_not_waited_for_without_end() {
    let dirs = scratch("waited-in-vain");
    open_and_write(&dirs, "first", "own");
    hide_mark(&dirs, "first");
    let dirs = PackDataDirs::new(&dirs.cache_dir);
    let start = std::time::Instant::now();

    dirs.wait_for_marks(3, Duration::from_millis(50));

    let waited = start.elapsed();
    assert!(waited >= Duration::from_millis(100), "{waited:?}");
    assert!(waited < Duration::from_secs(5), "{waited:?}");
  }

  #[test]
  fn marks_that_can_be_read_are_not_waited_for() {
    let dirs = scratch("not-waited");
    open_and_write(&dirs, "first", "own");
    let start = std::time::Instant::now();

    dirs.wait_for_marks(1, Duration::from_secs(5));

    let waited = start.elapsed();
    assert!(waited < Duration::from_secs(2), "{waited:?}");
  }

  #[test]
  fn name_of_a_folder_to_be_set_aside_later_is_not_used_again() {
    let dirs = scratch("aside-twice");
    open_and_write(&dirs, "first", "deleted pack");
    let in_use = dirs.opening.clone();
    dirs.set_leftovers_aside(None, "first").unwrap();
    drop(in_use);
    write_unmarked(&dirs, "first.own-1", "extra");

    dirs.set_leftovers_aside(None, "first").unwrap();
    let dirs = restarted(&dirs);

    assert_eq!(
      dirs.dir_names(),
      vec!["first.set-aside-1", "first.set-aside-2"]
    );
  }

  #[cfg(any(target_os = "windows", target_os = "macos"))]
  #[test]
  fn data_beside_a_freed_name_follows_a_rename_that_changes_only_case() {
    let dirs = scratch("case-only");
    open_and_write(&dirs, "Clock", "renamed pack");
    rename_pack_in_use(&dirs, "Clock", "other");
    open_and_write(&dirs, "Clock", "own");
    rename_pack(&dirs, "other", "fourth").unwrap();

    rename_pack(&dirs, "Clock", "clock").unwrap();

    assert_eq!(open_and_read(&dirs, "clock").as_deref(), Some("own"));
  }

  /// The way back that the pull request and the card tell.
  #[test]
  fn data_beside_a_broken_mark_opens_after_the_steps_by_hand() {
    let dirs = scratch("broken-by-hand");
    let dir = |name: &str| dirs.cache_dir.join(name);
    open_and_write(&dirs, "first", "own");
    rename_pack_in_use(&dirs, "first", "third");
    open_and_write(&dirs, "first", "new pack");
    fs::write(mark_path(&dirs, "first"), "").unwrap();
    open_and_write(&dirs, "third", "fresh");

    fs::rename(dir("third"), dir("moved away")).unwrap();
    fs::remove_file(mark_path(&dirs, "first")).unwrap();
    fs::rename(dir("first"), dir("third")).unwrap();
    let dirs = restarted(&dirs);

    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
    assert_eq!(open_and_read(&dirs, "first").as_deref(), Some("new pack"));
  }

  /// Does what the red notice says to do, and starts the app again.
  fn follow_notice(
    dirs: &PackDataDirs,
    old_dir_name: &str,
    new_id: &str,
  ) -> PackDataDirs {
    let opened = dirs.dir_to_open(new_id);
    let old_dir = dirs.cache_dir.join(old_dir_name);

    fs::rename(opened.path, dirs.cache_dir.join("moved away")).unwrap();
    let target = dirs.cache_dir.join(opened.name_for_data);
    assert!(!target.exists(), "{target:?}");
    fs::rename(old_dir, target).unwrap();
    restarted(dirs)
  }

  /// The steps of the red notice, when the pack opens a folder that still
  /// has the name of the pack that was deleted under the new ID.
  #[test]
  fn data_opens_after_the_steps_of_the_notice_whatever_the_folder_is_called(
  ) {
    let dirs = scratch("notice-steps-old-name");
    open_and_write(&dirs, "first", "own");
    open_and_write(&dirs, "second", "deleted");
    rename_pack_in_use(&dirs, "second", "third");
    open_and_write(&dirs, "locked", "locked");
    hide_mark(&dirs, "locked");
    let dirs = PackDataDirs::new(&dirs.cache_dir);
    assert!(rename_pack(&dirs, "first", "third").is_err());
    show_mark(&dirs, "locked");

    let dirs = follow_notice(&dirs, "first", "third");

    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
    assert_eq!(open_and_read(&dirs, "second"), None);
  }

  /// The steps of the red notice, when the pack's name is that of a folder
  /// with another pack's data.
  #[test]
  fn data_given_the_name_of_the_folder_moved_away_opens_beside_another_packs(
  ) {
    let dirs = scratch("notice-steps");
    open_and_write(&dirs, "first", "own");
    open_and_write(&dirs, "third", "other's");
    rename_pack_in_use(&dirs, "third", "other");
    open_and_write(&dirs, "locked", "locked");
    hide_mark(&dirs, "locked");
    let dirs = PackDataDirs::new(&dirs.cache_dir);
    assert!(rename_pack(&dirs, "first", "third").is_err());
    open_and_write(&dirs, "third", "fresh");
    show_mark(&dirs, "locked");

    let dirs = follow_notice(&dirs, "first", "third");

    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
    assert_eq!(open_and_read(&dirs, "other").as_deref(), Some("other's"));
  }

  #[test]
  fn unmarked_folder_a_pack_got_is_opened_when_its_name_gets_free() {
    let dirs = scratch("own-unmarked");
    open_and_write(&dirs, "first", "own");
    open_and_write(&dirs, "other", "other");
    rename_pack_in_use(&dirs, "first", "third");
    hide_mark(&dirs, "other");
    let dirs = PackDataDirs::new(&dirs.cache_dir);
    open_and_write(&dirs, "first", "new pack");
    show_mark(&dirs, "other");

    let dirs = restarted(&dirs);

    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
    assert_eq!(open_and_read(&dirs, "first").as_deref(), Some("new pack"));
  }

  #[test]
  fn rename_fails_while_a_mark_cannot_be_read() {
    let dirs = scratch("rename-unread");
    open_and_write(&dirs, "first", "own");
    hide_mark(&dirs, "first");
    let dirs = restarted(&dirs);

    assert!(dirs.dir_name("first").is_err());
    assert!(dirs
      .hand_over(None, "first", "third", &["third".to_string()])
      .is_err());
    assert!(dirs
      .move_to_new_id(None, "first", "third", &["third".to_string()])
      .is_err());

    show_mark(&dirs, "first");

    assert_eq!(
      rename_pack(&dirs, "first", "third").unwrap(),
      CacheMove::Moved
    );
    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
  }

  #[test]
  fn mark_read_too_late_for_a_lookup_still_counts_as_unread() {
    let dirs = scratch("read-too-late");
    open_and_write(&dirs, "first", "own");
    hide_mark(&dirs, "first");
    let dirs = restarted(&dirs);

    let changing = dirs.lock();
    dirs.dir_name_to_open("third");
    show_mark(&dirs, "first");
    let after_lookup = dirs.has_unread_mark();
    drop(changing);
    let _changing = dirs.lock();

    assert!(after_lookup);
    assert!(!dirs.has_unread_mark());
  }

  #[test]
  fn folder_is_looked_up_before_the_marks_are_checked() {
    let source = include_str!("pack_data_dirs.rs");
    let body = |start: &str| {
      let rest = source.split(start).nth(1).unwrap();
      rest.split("\n  }\n").next().unwrap()
    };
    let lookup = body("pub fn dir_name(");
    let hand_over = body("pub fn hand_over(");
    let move_to = body("fn move_unshared(");

    for (body, read) in [
      (lookup, "self.dir_name_to_open("),
      (hand_over, "self.set_leftovers_aside("),
      (move_to, "self.set_leftovers_aside("),
    ] {
      assert!(body.contains(read));
      assert!(body.find(read) < body.find("self.check_marks()?"));
    }
  }

  #[test]
  fn mark_that_is_not_text_is_broken_and_not_unread() {
    let dirs = scratch("not-text");
    open_and_write(&dirs, "first", "own");
    fs::write(mark_path(&dirs, "first"), [0xff, 0xfe, 0x00]).unwrap();

    assert_eq!(dirs.owner("first"), Owner::Broken);
  }

  #[test]
  fn broken_mark_of_one_pack_does_not_stop_the_rename_of_another() {
    let dirs = scratch("rename-beside-broken");
    open_and_write(&dirs, "second", "other");
    fs::write(mark_path(&dirs, "second"), "").unwrap();
    open_and_write(&dirs, "first", "own");

    let moved = rename_pack(&dirs, "first", "third").unwrap();

    assert_eq!(moved, CacheMove::Moved);
    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
  }

  #[test]
  fn pack_whose_id_cannot_name_a_folder_gets_a_path_and_no_loop() {
    let dirs = scratch("invalid-name");
    let id = "a|b\0c";

    assert_eq!(dirs.open(id).path, dirs.cache_dir.join(id));
    assert_eq!(
      dirs.open("Clock: big").path,
      dirs.cache_dir.join("Clock: big")
    );
  }

  #[test]
  fn data_that_its_mark_would_not_lead_to_is_told_as_not_moved() {
    let dirs = scratch("nested-in-use");
    open_and_write(&dirs, "author/first", "own");
    let from = dirs.dir_name("author/first").unwrap();
    let _in_use = dirs.opening.clone();

    let moved = dirs.move_to_new_id(
      from.as_deref(),
      "author/first",
      "third",
      &["third".to_string()],
    );

    assert!(moved.is_err());
  }

  #[test]
  fn handed_over_data_is_the_new_ids_before_its_folder_is_renamed() {
    let dirs = scratch("handed-over");
    open_and_write(&dirs, "first", "own");

    dirs
      .hand_over(Some("first"), "first", "third", &["third".to_string()])
      .unwrap();

    assert_eq!(dirs.dir_names(), vec!["first"]);
    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
  }

  #[test]
  fn data_shared_with_another_pack_is_not_handed_over() {
    let dirs = scratch("handed-over-shared");
    open_and_write(&dirs, "first", "shared");

    dirs
      .hand_over(
        Some("first"),
        "first",
        "third",
        &["FIRST".to_string(), "third".to_string()],
      )
      .unwrap();

    assert_eq!(dirs.owner("first"), Owner::Pack("first".to_string()));
  }

  #[test]
  fn folders_that_swapped_names_are_named_right_at_the_next_start() {
    let dirs = scratch("swap");
    write_unmarked(&dirs, "first", "of second");
    write_unmarked(&dirs, "second", "of first");
    dirs.write_mark("first", "second").unwrap();
    dirs.write_mark("second", "first").unwrap();

    let dirs = restarted(&dirs);

    assert_eq!(dirs.dir_names(), vec!["first", "second"]);
    assert_eq!(dirs.owner("first"), Owner::Pack("first".to_string()));
    assert_eq!(open_and_read(&dirs, "first").as_deref(), Some("of first"));
    assert_eq!(
      open_and_read(&dirs, "second").as_deref(),
      Some("of second")
    );
  }

  #[test]
  fn folders_that_wait_for_each_others_names_are_all_renamed() {
    let dirs = scratch("chain");
    open_and_write(&dirs, "first", "own");
    rename_pack_in_use(&dirs, "first", "third");
    open_and_write(&dirs, "first", "new pack");
    assert_eq!(dirs.dir_names(), vec!["first", "first.own-1"]);

    let dirs = restarted(&dirs);

    assert_eq!(dirs.dir_names(), vec!["first", "third"]);
    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
    assert_eq!(open_and_read(&dirs, "first").as_deref(), Some("new pack"));
  }

  #[test]
  fn folder_whose_name_is_not_free_stays_at_the_next_start() {
    let dirs = scratch("not-free");
    write_unmarked(&dirs, "first", "own");
    write_unmarked(&dirs, "third", "of an older version");
    dirs.write_mark("first", "third").unwrap();

    let dirs = restarted(&dirs);

    assert_eq!(dirs.dir_names(), vec!["first", "third"]);
    assert_eq!(open_and_read(&dirs, "third").as_deref(), Some("own"));
  }

  #[test]
  fn no_folder_is_renamed_while_a_widget_is_opening_one() {
    let dirs = scratch("opening");
    open_and_write(&dirs, "first", "own");

    let opening = dirs.open("first");
    let while_opening = rename_pack(&dirs, "first", "third").unwrap();
    assert!(opening.path.exists());
    drop(opening);

    assert_eq!(while_opening, CacheMove::NameInUse);
    assert!(!dirs.cache_dir.join("third").exists());
  }

  #[test]
  fn folder_left_between_two_names_is_still_its_packs() {
    let dirs = scratch("between-names");
    write_unmarked(&dirs, "second.own-1", "own");
    let mark = "{\"packId\":\"second\",\"dirName\":\"first\"}";
    fs::write(mark_path(&dirs, "second.own-1"), mark).unwrap();

    let dirs = restarted(&dirs);

    assert_eq!(dirs.dir_names(), vec!["second"]);
    assert_eq!(open_and_read(&dirs, "second").as_deref(), Some("own"));
  }

  #[cfg(target_os = "windows")]
  #[test]
  fn folder_named_after_another_pack_is_shared_when_ids_differ_in_case() {
    let dirs = scratch("case-elsewhere");
    open_and_write(&dirs, "first", "shared");
    rename_pack_in_use(&dirs, "first", "third");

    assert_eq!(open_and_read(&dirs, "THIRD").as_deref(), Some("shared"));
  }

  /// On Windows, IDs that differ only in case name one folder.
  #[cfg(target_os = "windows")]
  #[test]
  fn packs_whose_ids_differ_only_in_case_share_their_data() {
    let dirs = scratch("case");
    open_and_write(&dirs, "first", "shared");

    assert_eq!(open_and_read(&dirs, "FIRST").as_deref(), Some("shared"));
    assert_eq!(dirs.dir_names(), vec!["first"]);
  }
}
