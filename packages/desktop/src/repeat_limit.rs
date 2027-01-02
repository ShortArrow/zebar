use std::{
  collections::HashMap,
  fmt::{Debug, Write},
  sync::Mutex,
  time::{Duration, Instant},
};

use tracing::{
  field::{Field, Visit},
  level_filters::LevelFilter,
  Event, Level, Metadata, Subscriber,
};
use tracing_subscriber::layer::{Context, Filter};

/// Lets an error through once a minute, and drops the equal ones between.
///
/// Errors are equal if their target and all their fields are. A widget
/// whose browser is gone fails at every value it is sent, which would
/// otherwise grow the log for as long as the app runs.
#[derive(Default)]
pub struct ErrorsOnceAMinute(Mutex<RepeatLimit>);

impl<S: Subscriber> Filter<S> for ErrorsOnceAMinute {
  fn enabled(&self, metadata: &Metadata<'_>, _: &Context<'_, S>) -> bool {
    *metadata.level() == Level::ERROR
  }

  fn event_enabled(&self, event: &Event<'_>, _: &Context<'_, S>) -> bool {
    let mut text = EventText(event.metadata().target().to_string());
    event.record(&mut text);

    self
      .0
      .lock()
      .map_or(true, |mut limit| limit.allows(text.0, Instant::now()))
  }

  fn max_level_hint(&self) -> Option<LevelFilter> {
    Some(LevelFilter::ERROR)
  }
}

/// When each text was last let through, for the last minute.
#[derive(Default)]
struct RepeatLimit(HashMap<String, Instant>);

impl RepeatLimit {
  const PERIOD: Duration = Duration::from_secs(60);

  fn allows(&mut self, text: String, now: Instant) -> bool {
    self
      .0
      .retain(|_, let_through| now - *let_through < Self::PERIOD);

    let is_new = !self.0.contains_key(&text);

    if is_new {
      self.0.insert(text, now);
    }

    is_new
  }
}

/// The target of an event and its fields, without its time.
struct EventText(String);

impl Visit for EventText {
  fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
    let _ = write!(self.0, "\n{}={value:?}", field.name());
  }
}

#[cfg(test)]
mod tests {
  use std::time::{Duration, Instant};

  use super::RepeatLimit;

  #[test]
  fn a_text_is_let_through_again_after_a_minute() {
    let mut limit = RepeatLimit::default();
    let start = Instant::now();
    let after = |secs| start + Duration::from_secs(secs);

    assert!(limit.allows("gone".into(), start));
    assert!(!limit.allows("gone".into(), after(1)));
    assert!(!limit.allows("gone".into(), after(59)));
    assert!(limit.allows("gone".into(), after(60)));
    assert!(!limit.allows("gone".into(), after(61)));
  }

  #[test]
  fn a_text_does_not_hold_another_back() {
    let mut limit = RepeatLimit::default();
    let now = Instant::now();

    assert!(limit.allows("one".into(), now));
    assert!(limit.allows("two".into(), now));
    assert!(!limit.allows("one".into(), now));
  }

  #[test]
  fn texts_older_than_a_minute_are_forgotten() {
    let mut limit = RepeatLimit::default();
    let start = Instant::now();

    for n in 0..100 {
      limit.allows(n.to_string(), start);
    }
    limit.allows("later".into(), start + Duration::from_secs(60));

    assert_eq!(limit.0.len(), 1);
  }
}
