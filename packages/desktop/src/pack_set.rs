use std::{
  collections::HashMap,
  ops::{Deref, DerefMut},
  sync::Arc,
};

use tokio::sync::{Mutex, MutexGuard, OwnedMutexGuard};

use crate::widget_pack::WidgetPack;

/// The widget packs by their IDs.
///
/// The packs are changed only through `change`, and one change at a time:
/// a change waits for the one before it, and for the hold kept from it,
/// to be dropped. Reading does not wait for a hold.
#[derive(Debug)]
pub struct PackSet {
  packs: Mutex<HashMap<String, WidgetPack>>,
  changes: Arc<Mutex<()>>,
}

/// The packs, open for one change.
pub struct PackSetChange<'a> {
  packs: MutexGuard<'a, HashMap<String, WidgetPack>>,
  hold: PackSetHold,
}

/// Keeps the packs as a change left them: while it lives, no other change
/// starts.
#[derive(Debug)]
pub struct PackSetHold {
  _changes: OwnedMutexGuard<()>,
}

impl PackSet {
  pub fn new(packs: HashMap<String, WidgetPack>) -> Self {
    Self {
      packs: Mutex::new(packs),
      changes: Arc::new(Mutex::new(())),
    }
  }

  /// Returns a copy of the packs as they are now.
  pub async fn snapshot(&self) -> HashMap<String, WidgetPack> {
    self.packs.lock().await.clone()
  }

  /// Opens the packs for a change, after the changes and holds before it
  /// are over.
  pub async fn change(&self) -> PackSetChange<'_> {
    let changes = self.changes.clone().lock_owned().await;

    PackSetChange {
      hold: PackSetHold { _changes: changes },
      packs: self.packs.lock().await,
    }
  }
}

impl PackSetChange<'_> {
  /// Ends the change and keeps other changes from starting until the
  /// returned hold is dropped.
  pub fn keep_held(self) -> PackSetHold {
    self.hold
  }
}

impl Deref for PackSetChange<'_> {
  type Target = HashMap<String, WidgetPack>;

  fn deref(&self) -> &Self::Target {
    &self.packs
  }
}

impl DerefMut for PackSetChange<'_> {
  fn deref_mut(&mut self) -> &mut Self::Target {
    &mut self.packs
  }
}

#[cfg(test)]
mod tests {
  use std::time::Duration;

  use tokio::time::timeout;

  use super::*;

  /// Whether a change of `pack_set` can start now.
  async fn can_change(pack_set: &PackSet) -> bool {
    timeout(Duration::from_millis(50), pack_set.change())
      .await
      .is_ok()
  }

  #[tokio::test]
  async fn change_waits_for_the_hold_kept_from_the_change_before_it() {
    let pack_set = PackSet::new(HashMap::new());
    let hold = pack_set.change().await.keep_held();

    assert!(!can_change(&pack_set).await);

    drop(hold);
    assert!(can_change(&pack_set).await);
  }

  #[tokio::test]
  async fn change_waits_for_the_change_before_it() {
    let pack_set = PackSet::new(HashMap::new());
    let change = pack_set.change().await;

    assert!(!can_change(&pack_set).await);

    drop(change);
    assert!(can_change(&pack_set).await);
  }

  #[tokio::test]
  async fn packs_can_be_read_while_a_hold_lives() {
    let pack_set = PackSet::new(HashMap::new());
    let _hold = pack_set.change().await.keep_held();

    let read = timeout(Duration::from_millis(50), pack_set.snapshot());

    assert!(read.await.is_ok());
  }
}
