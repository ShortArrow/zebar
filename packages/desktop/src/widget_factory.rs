use std::{
  collections::HashMap,
  fs,
  future::Future,
  io,
  path::{Path, PathBuf},
  sync::{
    atomic::{AtomicU32, Ordering},
    Arc,
  },
  time::Duration,
};

use anyhow::{bail, Context};
use serde::Serialize;
use tauri::{
  self, AppHandle, Manager, PhysicalPosition, PhysicalSize, WebviewUrl,
  WebviewWindowBuilder, WindowEvent,
};
use tokio::{
  sync::{broadcast, Mutex},
  task,
};
use tracing::{error, info, warn};

#[cfg(target_os = "macos")]
use crate::common::macos::WindowExtMacOs;
#[cfg(target_os = "windows")]
use crate::common::windows::{remove_app_bar, WindowExtWindows};
use crate::{
  app_settings::AppSettings,
  asset_server::create_init_url,
  common::PathExt,
  monitor_state::{Monitor, MonitorState},
  pack_data_dirs::PackDataDirs,
  widget_pack::{
    AnchorPoint, DockConfig, DockEdge, PackRename, WidgetConfig,
    WidgetPack, WidgetPackManager, WidgetPlacement, ZOrder,
  },
};

/// Manages the creation of Zebar widgets.
#[derive(Debug)]
pub struct WidgetFactory {
  /// Handle to the Tauri application.
  app_handle: AppHandle,

  /// Reference to `AppSettings`.
  app_settings: Arc<AppSettings>,

  _close_rx: broadcast::Receiver<String>,

  pub close_tx: broadcast::Sender<String>,

  /// Reference to `WidgetPackManager`.
  widget_pack_manager: Arc<WidgetPackManager>,

  _open_rx: broadcast::Receiver<WidgetState>,

  pub open_tx: broadcast::Sender<WidgetState>,

  _data_stayed_rx: broadcast::Receiver<PackDataStayed>,

  /// Tells of browser data that did not follow the rename of its pack.
  pub data_stayed_tx: broadcast::Sender<PackDataStayed>,

  /// Reference to `MonitorState`.
  monitor_state: Arc<MonitorState>,

  /// Running total of widgets created.
  ///
  /// Used to generate unique widget ID's which are used as Tauri window
  /// labels.
  widget_count: Arc<AtomicU32>,

  /// Map of widget ID's to their states.
  widget_states: Arc<Mutex<HashMap<String, WidgetState>>>,

  /// Which folder each pack keeps its browser data in.
  pack_data_dirs: Arc<Mutex<PackDataDirs>>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct WidgetState {
  /// Unique identifier for the widget.
  ///
  /// Used as the Tauri window label.
  pub id: String,

  /// Name of the widget.
  pub name: String,

  /// Unique identifier for the widget pack.
  pub pack_id: String,

  /// Whether the widget is a preview.
  pub is_preview: bool,

  /// Handle to the underlying Tauri window.
  ///
  /// This is only available on Windows.
  pub window_handle: Option<isize>,

  /// User-defined config for the widget.
  pub config: WidgetConfig,

  /// Absolute path to the widget's HTML file.
  pub html_path: PathBuf,

  /// How the widget was opened.
  pub open_options: WidgetOpenOptions,
}

/// What became of a pack's browser data when the pack was renamed.
#[derive(Debug, PartialEq)]
enum CacheMove {
  /// The data is now under the new ID.
  Moved,

  /// The pack had no data.
  NothingToMove,

  /// The ID of another pack is the name of the data's folder, or differs
  /// only in case from that name or from the new ID, so nothing was
  /// moved. Where such names are one folder, the data can be the other
  /// pack's too.
  SharedWithAnotherPack,
}

/// Browser data of a renamed pack that could neither be moved to the new
/// ID nor be recorded as staying where it is. The pack's widgets open with
/// it until the app quits, and may open without it after that.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackDataStayed {
  /// The ID the pack had.
  pub old_id: String,

  /// The ID the pack has now.
  pub new_id: String,

  /// The folder the data is in.
  pub old_dir: PathBuf,

  /// Whether `old_dir` is there after the try, so that the data can be
  /// said to be in it.
  pub old_dir_exists: bool,

  /// The folder the pack's widgets open their data in after a restart.
  pub new_dir: PathBuf,
}

impl PackDataStayed {
  /// Returns what to tell about the data of the pack `old_id`, renamed to
  /// `new_id`, after the try to move it from the folder `dir_name` of
  /// `cache_dir` ended as `moved`. `dir_exists` says whether that folder
  /// is there after the try.
  ///
  /// It is `None` unless the try failed and `is_recorded` says that the
  /// record of the folder was not written. It is `None` too when no try
  /// was made or nothing was moved because of another pack: the folder
  /// named after `new_id` can then be the other pack's, and `new_dir`
  /// must not be told as one to move away.
  fn after(
    moved: &Option<Result<CacheMove, String>>,
    cache_dir: &Path,
    old_id: &str,
    new_id: &str,
    dir_name: &str,
    is_recorded: bool,
    dir_exists: bool,
  ) -> Option<Self> {
    if is_recorded || !matches!(moved, Some(Err(_))) {
      return None;
    }

    Some(Self {
      old_id: old_id.to_string(),
      new_id: new_id.to_string(),
      old_dir: cache_dir.join(dir_name),
      old_dir_exists: dir_exists,
      new_dir: cache_dir.join(new_id),
    })
  }
}

/// Name of the event that tells the settings window of a
/// `PackDataStayed`.
pub const PACK_DATA_STAYED_EVENT: &str = "pack-data-stayed";

/// One step of making a pack's open widgets and browser data follow its
/// rename.
#[derive(Debug, PartialEq)]
enum RenameStep {
  /// Close the window of a widget.
  Close {
    widget_id: String,
    window_handle: Option<isize>,
  },

  /// Move the pack's browser data to the new ID.
  MoveCache,

  /// Open a widget by its name, its open options and its preview flag.
  Open(String, WidgetOpenOptions, bool),
}

/// How often to try to move the browser data of a renamed pack. The
/// browser lets go of the data a moment after the pack's last widget
/// closes.
const CACHE_MOVE_ATTEMPTS: u32 = 100;

/// How long to wait between two such tries.
const CACHE_MOVE_PAUSE: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetOpenOptions {
  Standalone(WidgetPlacement),
  Preset(String),
}

struct WidgetCoordinates {
  size: PhysicalSize<i32>,
  position: PhysicalPosition<i32>,
  offset: PhysicalPosition<i32>,
  anchor: AnchorPoint,
  monitor: Monitor,
}

impl WidgetCoordinates {
  /// Gets which monitor edge (top, bottom, left, right) the widget is
  /// closest to.
  ///
  /// This is determined by dividing the monitor into four triangular
  /// quadrants (forming an "X") and checking which quadrant contains the
  /// widget's center point.
  fn closest_edge(&self) -> DockEdge {
    let widget_center = PhysicalPosition::new(
      self.position.x + (self.size.width / 2),
      self.position.y + (self.size.height / 2),
    );

    let monitor_center = PhysicalPosition::new(
      self.monitor.x + (self.monitor.width as i32 / 2),
      self.monitor.y + (self.monitor.height as i32 / 2),
    );

    // Get relative position from monitor center.
    let delta_x = widget_center.x - monitor_center.x;
    let delta_y = widget_center.y - monitor_center.y;

    match delta_x.abs() > delta_y.abs() {
      // Widget is in left or right triangle.
      true => {
        if delta_x > 0 {
          DockEdge::Right
        } else {
          DockEdge::Left
        }
      }
      // Widget is in top or bottom triangle.
      false => {
        if delta_y > 0 {
          DockEdge::Bottom
        } else {
          DockEdge::Top
        }
      }
    }
  }
}

impl WidgetFactory {
  /// Creates a new `WidgetFactory` instance.
  pub fn new(
    app_handle: &AppHandle,
    app_settings: Arc<AppSettings>,
    widget_pack_manager: Arc<WidgetPackManager>,
    monitor_state: Arc<MonitorState>,
  ) -> Self {
    let (open_tx, _open_rx) = broadcast::channel(16);
    let (close_tx, _close_rx) = broadcast::channel(16);
    let (data_stayed_tx, _data_stayed_rx) = broadcast::channel(16);
    let pack_data_dirs =
      PackDataDirs::load(&app_settings.webview_cache_dir);

    Self {
      app_handle: app_handle.clone(),
      app_settings,
      _close_rx,
      close_tx,
      widget_pack_manager,
      _open_rx,
      open_tx,
      _data_stayed_rx,
      data_stayed_tx,
      monitor_state,
      widget_count: Arc::new(AtomicU32::new(0)),
      widget_states: Arc::new(Mutex::new(HashMap::new())),
      pack_data_dirs: Arc::new(Mutex::new(pack_data_dirs)),
    }
  }

  /// Opens widget by a given widget pack ID and widget name.
  pub async fn start_widget_by_id(
    &self,
    pack_id: &str,
    widget_name: &str,
    open_options: &WidgetOpenOptions,
    is_preview: bool,
  ) -> anyhow::Result<()> {
    let widget_pack = self
      .widget_pack_manager
      .widget_pack_by_id(pack_id)
      .await
      .with_context(|| {
        format!("No widget pack found for '{}'.", pack_id)
      })?;

    self
      .start_widget_by_pack(
        &widget_pack,
        widget_name,
        open_options,
        is_preview,
      )
      .await
  }

  /// Opens widget from a resolved widget pack and widget name.
  pub async fn start_widget_by_pack(
    &self,
    widget_pack: &WidgetPack,
    widget_name: &str,
    open_options: &WidgetOpenOptions,
    is_preview: bool,
  ) -> anyhow::Result<()> {
    let widget_config = widget_pack
      .config
      .widgets
      .iter()
      .find(|entry| entry.name == widget_name)
      .with_context(|| {
        format!(
          "No widget named '{}' found in widget pack '{}'.",
          widget_name, widget_pack.id
        )
      })?;

    // No-op if preset is already open.
    if let WidgetOpenOptions::Preset(_) = open_options {
      let is_preset_open = {
        self
          .widget_states
          .lock()
          .await
          .values()
          .find(|state| {
            state.pack_id == widget_pack.id
              && state.name == widget_config.name
              && state.open_options == *open_options
          })
          .is_some()
      };

      if is_preset_open {
        return Ok(());
      }
    }

    // Extract placement from widget preset (if applicable).
    let placement = match open_options {
      WidgetOpenOptions::Standalone(placement) => placement,
      WidgetOpenOptions::Preset(name) => {
        &widget_config
          .presets
          .iter()
          .find(|preset| preset.name == *name)
          .with_context(|| {
            format!(
              "No preset with name '{}' at config '{}'.",
              name,
              widget_pack.config_path.display()
            )
          })?
          .placement
      }
    };

    for coordinates in self.widget_coordinates(placement).await {
      let new_count =
        self.widget_count.fetch_add(1, Ordering::Relaxed) + 1;

      // Use running widget count as a unique label for the Tauri window.
      let widget_id = format!("widget-{}", new_count);

      info!(
        "Creating window {} for {} from {}",
        widget_id, widget_name, widget_pack.id
      );

      let html_path =
        widget_pack.directory_path.join(&widget_config.html_path);

      if !html_path.exists() {
        bail!(
          "HTML file not found at '{}' for config '{}'.",
          widget_config.html_path.display(),
          widget_pack.config_path.display()
        )
      }

      let webview_url = WebviewUrl::External(
        create_init_url(
          &widget_pack.directory_path,
          &html_path,
          widget_pack.include_files(),
        )
        .await?,
      );

      // LINT: `state` is only used on Windows.
      #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
      let mut state = WidgetState {
        id: widget_id.clone(),
        name: widget_name.to_string(),
        pack_id: widget_pack.id.clone(),
        window_handle: None,
        config: widget_config.clone(),
        html_path: html_path.canonicalize_pretty()?,
        open_options: open_options.clone(),
        is_preview,
      };

      let window = WebviewWindowBuilder::new(
        &self.app_handle,
        widget_id.clone(),
        webview_url,
      )
      .title(format!("Zebar - {} / {}", widget_pack.id, widget_name))
      .focused(widget_config.focused)
      .skip_taskbar(!widget_config.shown_in_taskbar)
      .visible_on_all_workspaces(true)
      .transparent(widget_config.transparent)
      .shadow(false)
      .decorations(false)
      .resizable(widget_config.resizable)
      .initialization_script(&self.initialization_script(&state)?)
      // Widgets from the same pack share their browser cache (i.e.
      // `localStorage`, `sessionStorage`, SW cache, etc.).
      // TODO: Add this as an ext method on the Tauri window.
      .data_directory(self.data_dir_to_open(&widget_pack.id).await)
      .build()?;

      // Widget coordinates might be modified when docked to an edge.
      let (size, position) = match placement.dock_to_edge.enabled {
        false => (coordinates.size, coordinates.position),
        true => self.dock_to_edge(
          &window,
          &placement.dock_to_edge,
          &coordinates,
        )?,
      };

      // Adjust the z-order of the window.
      Self::set_z_order(&window, &widget_config.z_order, placement)?;

      info!("Positioning widget to {:?} {:?}", size, position);

      // On Windows, we need to set the position twice to account for
      // different monitor scale factors. Using the logical position/size
      // positions the window incorrectly (see: https://github.com/glzr-io/zebar/issues/273).
      #[cfg(windows)]
      {
        let _ = window.set_size(size);
        let _ = window.set_position(position);
        let _ = window.set_size(size);
        let _ = window.set_position(position);
      }

      // On macOS/Linux, convert to logical coordinates using the target
      // monitor's scale factor. Using the physical position/size positions
      // the window incorrectly.
      #[cfg(not(windows))]
      {
        let scale_factor = coordinates.monitor.scale_factor as f64;
        let _ = window.set_size(size.to_logical::<f64>(scale_factor));
        let _ =
          window.set_position(position.to_logical::<f64>(scale_factor));
      }

      // On Windows, Tauri's `skip_taskbar` option isn't 100% reliable,
      // so we also set the window as a tool window.
      #[cfg(target_os = "windows")]
      let _ = window
        .as_ref()
        .window()
        .set_tool_window(!widget_config.shown_in_taskbar);

      // Store the underlying window handle (Windows only).
      #[cfg(target_os = "windows")]
      {
        state.window_handle = {
          let handle =
            window.hwnd().context("Failed to get window handle.")?;

          Some(handle.0 as isize)
        };
      }

      {
        let mut widget_states = self.widget_states.lock().await;
        widget_states.insert(state.id.clone(), state.clone());
      }

      self.register_window_events(&window, widget_id)?;
      self.open_tx.send(state)?;
    }

    Ok(())
  }

  /// Sets the z-order of the window.
  fn set_z_order(
    window: &tauri::WebviewWindow,
    z_order: &ZOrder,
    // LINT: `placement` is only used on macOS.
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    placement: &WidgetPlacement,
  ) -> anyhow::Result<()> {
    // On macOS, the window level must be set above the menu bar or at the
    // bottom-most level to prevent it from being shifted down beneath the
    // menu bar.
    #[cfg(target_os = "macos")]
    {
      if placement.dock_to_edge.enabled
        && placement.dock_to_edge.edge == Some(DockEdge::Top)
      {
        return if *z_order == ZOrder::TopMost {
          window.as_ref().window().set_above_menu_bar()
        } else {
          window
            .set_always_on_bottom(true)
            .map_err(anyhow::Error::from)
        };
      }
    }

    match z_order {
      ZOrder::Normal => {
        // Default z-order, no special handling needed.
        Ok(())
      }
      ZOrder::TopMost => {
        #[cfg(not(target_os = "macos"))]
        {
          window.set_always_on_top(true).map_err(anyhow::Error::from)
        }
        // On macOS, we need to set the window above the menu bar for it
        // to truly be always on top.
        #[cfg(target_os = "macos")]
        {
          window.as_ref().window().set_above_menu_bar()
        }
      }
      ZOrder::BottomMost => window
        .set_always_on_bottom(true)
        .map_err(anyhow::Error::from),
    }
  }

  /// Dock the widget window to a given edge. This might result in the
  /// window being resized or repositioned (e.g. if a window is already
  /// docked to the given edge).
  ///
  /// Returns the new window size and position.
  fn dock_to_edge(
    &self,
    // LINT: `window` and `dock_config` are only used on Windows.
    #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
    window: &tauri::WebviewWindow,
    #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
    dock_config: &DockConfig,
    coords: &WidgetCoordinates,
  ) -> anyhow::Result<(PhysicalSize<i32>, PhysicalPosition<i32>)> {
    #[cfg(not(target_os = "windows"))]
    {
      Ok((coords.size, coords.position))
    }

    #[cfg(target_os = "windows")]
    {
      // Disallow docking with a centered anchor point. Doesn't make sense.
      if coords.anchor == AnchorPoint::Center {
        return Ok((coords.size, coords.position));
      }

      let edge = dock_config.edge.unwrap_or_else(|| coords.closest_edge());

      // Offset from the monitor edge to the window.
      let offset = match edge {
        DockEdge::Top => coords.offset.y,
        DockEdge::Bottom => -coords.offset.y,
        DockEdge::Left => coords.offset.x,
        DockEdge::Right => -coords.offset.x,
      };

      // Length of the window perpendicular to the monitor edge.
      let window_length = if edge.is_horizontal() {
        coords.size.height
      } else {
        coords.size.width
      };

      // Margin to reserve *after* the window. Can be negative, but should
      // not be smaller than the size of the window.
      let window_margin = dock_config
        .window_margin
        .to_px_scaled(window_length, coords.monitor.scale_factor)
        .clamp(-coords.size.height, i32::MAX);

      let monitor_length = if edge.is_horizontal() {
        coords.monitor.height
      } else {
        coords.monitor.width
      };

      // Prevent the reserved amount from exceeding 50% of the monitor
      // size. This maximum is arbitrary but should be sufficient for
      // most cases.
      let reserved_length = (offset + window_length + window_margin)
        .clamp(0, monitor_length as i32 / 2);

      let reserve_size = if edge.is_horizontal() {
        PhysicalSize::new(coords.monitor.width as i32, reserved_length)
      } else {
        PhysicalSize::new(reserved_length, coords.monitor.height as i32)
      };

      let reserve_position = match edge {
        DockEdge::Top | DockEdge::Left => {
          PhysicalPosition::new(coords.monitor.x, coords.monitor.y)
        }
        DockEdge::Bottom => PhysicalPosition::new(
          coords.monitor.x,
          coords.monitor.y + coords.monitor.height as i32
            - reserved_length,
        ),
        DockEdge::Right => PhysicalPosition::new(
          coords.monitor.x + coords.monitor.width as i32 - reserved_length,
          coords.monitor.y,
        ),
      };

      let (allocated_size, allocated_position) = window
        .as_ref()
        .window()
        .allocate_app_bar(reserve_size, reserve_position, edge)?;

      // Adjust the size to account for the window margin.
      let final_size = if edge.is_horizontal() {
        PhysicalSize::new(
          allocated_size.width,
          allocated_size.height.saturating_sub(window_margin.abs()),
        )
      } else {
        PhysicalSize::new(
          allocated_size.width.saturating_sub(window_margin.abs()),
          allocated_size.height,
        )
      };

      // Adjust position if we're docked to bottom or right edge to account
      // for the size reduction.
      let final_position = match edge {
        DockEdge::Bottom => PhysicalPosition::new(
          allocated_position.x,
          allocated_position.y
            + (allocated_size.height - final_size.height),
        ),
        DockEdge::Right => PhysicalPosition::new(
          allocated_position.x + (allocated_size.width - final_size.width),
          allocated_position.y,
        ),
        _ => allocated_position,
      };

      tracing::info!(
        "Docked widget to edge '{:?}' with size {:?} and position {:?}.",
        edge,
        final_size,
        final_position
      );

      Ok((final_size, final_position))
    }
  }

  /// Opens presets that are configured to be launched on startup.
  pub async fn startup(&self) -> anyhow::Result<()> {
    let startup_configs = self.app_settings.startup_configs().await;

    for startup_config in startup_configs {
      if let Err(err) = self
        .start_widget_by_id(
          &startup_config.pack,
          &startup_config.widget,
          &WidgetOpenOptions::Preset(startup_config.preset),
          false,
        )
        .await
      {
        tracing::error!("Failed to start widget on startup: {:?}", err);
      }
    }

    Ok(())
  }

  fn initialization_script(
    &self,
    state: &WidgetState,
  ) -> anyhow::Result<String> {
    let state_script =
      format!("window.__ZEBAR_STATE={};", serde_json::to_string(state)?);

    let sw_script = include_str!("../resources/initialization-script.js");

    Ok(format!("{state_script}\n{sw_script}"))
  }

  /// Registers window events for a given widget.
  fn register_window_events(
    &self,
    window: &tauri::WebviewWindow,
    widget_id: String,
  ) -> anyhow::Result<()> {
    let widget_states = self.widget_states.clone();
    let close_tx = self.close_tx.clone();

    window.on_window_event(move |event| {
      if let WindowEvent::Destroyed = event {
        let widget_states = widget_states.clone();
        let close_tx = close_tx.clone();
        let widget_id = widget_id.clone();

        task::spawn(async move {
          let mut widget_states = widget_states.lock().await;

          // Remove the widget state.
          // LINT: `state` is only used on Windows.
          #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
          let state = widget_states.remove(&widget_id);

          // Ensure appbar space is deallocated on close.
          #[cfg(target_os = "windows")]
          {
            if let Some(window_handle) =
              state.and_then(|state| state.window_handle)
            {
              let _ = remove_app_bar(window_handle);
            }
          }

          // Broadcast the close event.
          if let Err(err) = close_tx.send(widget_id) {
            error!("Failed to send window close event: {:?}", err);
          }
        });
      }
    });

    Ok(())
  }

  /// Returns coordinates for window placement based on the given config.
  async fn widget_coordinates(
    &self,
    placement: &WidgetPlacement,
  ) -> Vec<WidgetCoordinates> {
    let mut coordinates = vec![];

    let monitors = self
      .monitor_state
      .monitors_by_selection(&placement.monitor_selection)
      .await;

    for monitor in monitors {
      let monitor_width = monitor.width as i32;
      let monitor_height = monitor.height as i32;

      // Pixel values should be scaled by the monitor's scale factor,
      // whereas percentage values are left as-is. This is because the
      // percentage values are already relative to the monitor's size.
      let window_width = placement
        .width
        .to_px_scaled(monitor_width, monitor.scale_factor);

      let window_height = placement
        .height
        .to_px_scaled(monitor_height, monitor.scale_factor);

      let window_size = PhysicalSize::new(window_width, window_height);

      let (anchor_x, anchor_y) = match placement.anchor {
        AnchorPoint::TopLeft => (monitor.x, monitor.y),
        AnchorPoint::TopCenter => (
          monitor.x + (monitor_width / 2) - (window_size.width / 2),
          monitor.y,
        ),
        AnchorPoint::TopRight => {
          (monitor.x + monitor_width - window_size.width, monitor.y)
        }
        AnchorPoint::CenterLeft => (
          monitor.x,
          monitor.y + (monitor_height / 2) - (window_size.height / 2),
        ),
        AnchorPoint::Center => (
          monitor.x + (monitor_width / 2) - (window_size.width / 2),
          monitor.y + (monitor_height / 2) - (window_size.height / 2),
        ),
        AnchorPoint::CenterRight => (
          monitor.x + monitor_width - window_size.width,
          monitor.y + (monitor_height / 2) - (window_size.height / 2),
        ),
        AnchorPoint::BottomLeft => {
          (monitor.x, monitor.y + monitor_height - window_size.height)
        }
        AnchorPoint::BottomCenter => (
          monitor.x + (monitor_width / 2) - (window_size.width / 2),
          monitor.y + monitor_height - window_size.height,
        ),
        AnchorPoint::BottomRight => (
          monitor.x + monitor_width - window_size.width,
          monitor.y + monitor_height - window_size.height,
        ),
      };

      let offset_x = placement
        .offset_x
        .to_px_scaled(monitor_width, monitor.scale_factor);

      let offset_y = placement
        .offset_y
        .to_px_scaled(monitor_height, monitor.scale_factor);

      let window_position =
        PhysicalPosition::new(anchor_x + offset_x, anchor_y + offset_y);

      coordinates.push(WidgetCoordinates {
        size: window_size,
        position: window_position,
        offset: PhysicalPosition::new(offset_x, offset_y),
        monitor: monitor.clone(),
        anchor: placement.anchor,
      });
    }

    coordinates
  }

  /// Closes a single widget by a given widget ID.
  pub fn stop_by_id(&self, widget_id: &str) -> anyhow::Result<()> {
    let window = self
      .app_handle
      .get_webview_window(widget_id)
      .context("No Tauri window found for the given widget ID.")?;

    window.close()?;

    Ok(())
  }

  /// Closes all widgets of the given preset name.
  pub async fn stop_by_preset(
    &self,
    pack_id: &str,
    widget_name: &str,
    preset_name: &str,
  ) -> anyhow::Result<()> {
    let widget_states = self.states().await;

    let found_widget_states = widget_states.values().filter(|state| {
      state.pack_id == *pack_id
        && state.name == *widget_name
        && matches!(
          &state.open_options,
          WidgetOpenOptions::Preset(name) if name == preset_name
        )
    });

    for widget_state in found_widget_states {
      self.stop_by_id(&widget_state.id)?;
    }

    Ok(())
  }

  /// Stops any currently running preview widget(s).
  pub async fn stop_all_previews(&self) -> anyhow::Result<()> {
    tracing::info!("Stopping all preview widgets.");

    // Find widget states marked as previews.
    let preview_widget_ids = {
      let widget_states = self.widget_states.lock().await;
      widget_states
        .iter()
        .filter(|(_, state)| state.is_preview)
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>()
    };

    // Stop each preview widget.
    for widget_id in preview_widget_ids {
      self.stop_by_id(&widget_id)?;
    }

    Ok(())
  }

  /// Relaunches all currently open widgets.
  pub async fn relaunch_all(&self) -> anyhow::Result<()> {
    let widget_ids =
      { self.widget_states.lock().await.keys().cloned().collect() };

    self.relaunch_by_ids(&widget_ids).await
  }

  /// Relaunches widgets with the given widget ID's.
  pub async fn relaunch_by_ids(
    &self,
    widget_ids: &Vec<String>,
  ) -> anyhow::Result<()> {
    let changed_states = {
      let mut widget_states = self.widget_states.lock().await;

      // Optimistically clear running widget states.
      widget_ids
        .iter()
        .filter_map(|id| widget_states.remove(id))
        .inspect(
          // LINT: `widget_state` is only used on Windows.
          #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
          |widget_state| {
            // Need to clean up any appbars prior to restarting.
            #[cfg(target_os = "windows")]
            {
              if let Some(window_handle) = widget_state.window_handle {
                let _ = remove_app_bar(window_handle);
              }
            }
          },
        )
        .collect::<Vec<_>>()
    };

    launch_each(changed_states, |widget_state| async move {
      info!(
        "Relaunching widget {} from {} (#{}).",
        widget_state.name, widget_state.pack_id, widget_state.id
      );

      let _ = self.stop_by_id(&widget_state.id);

      self
        .start_widget_by_id(
          &widget_state.pack_id,
          &widget_state.name,
          &widget_state.open_options,
          false,
        )
        .await
        .with_context(|| {
          format!("{} from {}", widget_state.name, widget_state.pack_id)
        })
    })
    .await
  }

  /// Relaunches widgets with the given config paths.
  pub async fn relaunch_by_name(
    &self,
    pack_id: &str,
    widget_name: &str,
  ) -> anyhow::Result<()> {
    let widget_ids = {
      self
        .widget_states
        .lock()
        .await
        .iter()
        .filter(|(_, state)| {
          state.pack_id == *pack_id && state.name == *widget_name
        })
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>()
    };

    self.relaunch_by_ids(&widget_ids).await
  }

  /// Makes the open widgets and the browser data of the pack `old_id`
  /// follow its rename to `new_id`.
  ///
  /// The pack's widgets are closed, its browser data (i.e.
  /// `localStorage`) is moved to the new ID, and the widgets are opened
  /// again under the new ID, as `rename_steps` orders it. If the data
  /// cannot be moved, it stays in its folder and the widgets open with
  /// it there, as `PackDataDirs` records.
  ///
  /// `rename` keeps the packs as the rename left them until this is
  /// done, so the pack still has its new ID when its widgets open.
  pub async fn follow_pack_rename(&self, rename: PackRename) {
    let (old_id, new_id) =
      (rename.old_id.as_str(), rename.new_id.as_str());
    info!("Following the rename of pack {} to {}.", old_id, new_id);

    let widgets = {
      let mut widget_states = self.widget_states.lock().await;

      Self::take_widgets_of_renamed_pack(
        &mut widget_states,
        old_id,
        new_id,
      )
    };

    for step in Self::rename_steps(&widgets) {
      match step {
        RenameStep::Close {
          widget_id,
          // LINT: `window_handle` is only used on Windows.
          #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
          window_handle,
        } => {
          // Need to clean up any appbars prior to restarting.
          #[cfg(target_os = "windows")]
          {
            if let Some(window_handle) = window_handle {
              let _ = remove_app_bar(window_handle);
            }
          }

          let _ = self.stop_by_id(&widget_id);
        }
        RenameStep::MoveCache => {
          self.move_pack_cache_and_tell(old_id, new_id).await;
        }
        RenameStep::Open(name, open_options, is_preview) => {
          if let Err(err) = self
            .start_widget_by_id(new_id, &name, &open_options, is_preview)
            .await
          {
            error!(
              "Failed to reopen widget {} from renamed pack {}: {:?}",
              name, new_id, err
            );
          }
        }
      }
    }
  }

  /// Moves the browser data of the pack `old_id` to `new_id`, waiting for
  /// the browser to let go of it, records the folder the pack keeps its
  /// data in, logs what became of the data, and tells `data_stayed_tx`
  /// of data that stayed.
  async fn move_pack_cache_and_tell(&self, old_id: &str, new_id: &str) {
    let cache_dir = self.app_settings.webview_cache_dir.clone();

    let live_pack_ids = self.live_pack_ids().await;

    let (old_dir_name, keeps_its_folder) = {
      let mut dirs = self.pack_data_dirs.lock().await;

      // Not `dir_name`: a pack that never opened may be named after a
      // folder that is recorded as another pack's.
      let old_dir_name = Self::data_dir_name_to_open(
        &mut dirs,
        &cache_dir,
        old_id,
        &live_pack_ids,
      );
      let keeps_its_folder =
        Self::keeps_data_dir_on_rename(&dirs, old_id, new_id);

      // Recorded before the move, so that the data is found if the app
      // quits, or a widget opens, while the move is tried.
      dirs.renamed(old_id, new_id, &old_dir_name);
      self.save_pack_data_dirs(&dirs);

      (old_dir_name, keeps_its_folder)
    };

    let moved = match keeps_its_folder {
      true => None,
      false => {
        let (cache_dir, from, new) =
          (cache_dir.clone(), old_dir_name.clone(), new_id.to_string());

        Some(
          task::spawn_blocking(move || {
            Self::move_pack_cache_retrying(
              &cache_dir,
              &from,
              &new,
              &live_pack_ids,
              CACHE_MOVE_ATTEMPTS,
              CACHE_MOVE_PAUSE,
            )
          })
          .await
          .map_err(|err| err.to_string())
          .and_then(|moved| moved.map_err(|err| err.to_string())),
        )
      }
    };

    let dir_name = Self::data_dir_name_after_rename(
      &moved,
      &old_dir_name,
      old_id,
      new_id,
    );

    let is_recorded = {
      let mut dirs = self.pack_data_dirs.lock().await;
      dirs.renamed(old_id, new_id, &dir_name);
      self.save_pack_data_dirs(&dirs)
    };

    match &moved {
      Some(Ok(moved)) => info!(
        "Browser data of pack {} renamed to {}: {:?}.",
        old_id, new_id, moved
      ),
      Some(Err(err)) => warn!(
        "Browser data of pack {} renamed to {} stays in the folder {}: {}",
        old_id, new_id, dir_name, err
      ),
      None => info!(
        "Browser data of pack {} renamed to {} stays in the folder {}.",
        old_id, new_id, dir_name
      ),
    }

    let stayed = PackDataStayed::after(
      &moved,
      &cache_dir,
      old_id,
      new_id,
      &dir_name,
      is_recorded,
      cache_dir.join(&dir_name).is_dir(),
    );

    if let Some(stayed) = stayed {
      let _ = self.data_stayed_tx.send(stayed);
    }
  }

  /// Returns the IDs of all packs.
  async fn live_pack_ids(&self) -> Vec<String> {
    self
      .widget_pack_manager
      .widget_packs()
      .await
      .into_keys()
      .collect()
  }

  /// Writes the record of pack data folders, and returns whether it was
  /// written. A failure is logged as an error, so it is in `errors.log`.
  fn save_pack_data_dirs(&self, dirs: &PackDataDirs) -> bool {
    match dirs.save(&self.app_settings.webview_cache_dir) {
      Ok(()) => true,
      Err(err) => {
        error!("Could not write the record of pack data folders: {}", err);
        false
      }
    }
  }

  /// Whether the pack `old_id` keeps its data folder, with no try to
  /// move it, when it is renamed to `new_id`: when the folder is already
  /// named `new_id`, or when the folder named `new_id` is the recorded
  /// folder of another pack, which a move would take from that pack.
  fn keeps_data_dir_on_rename(
    dirs: &PackDataDirs,
    old_id: &str,
    new_id: &str,
  ) -> bool {
    dirs.dir_name(old_id) == new_id
      || dirs.is_dir_of_another_pack(new_id, old_id)
  }

  /// Returns the name of the folder the pack `old_id`, renamed to
  /// `new_id`, keeps its data in after the try to move the data from the
  /// folder `old_dir_name` ended as `moved`.
  ///
  /// It is `old_dir_name` when the try failed or none was made, and also
  /// when nothing was moved because of another pack's ID while the folder
  /// was not named after `old_id`: that folder is recorded as this pack's
  /// alone. Otherwise it is `new_id`.
  fn data_dir_name_after_rename(
    moved: &Option<Result<CacheMove, String>>,
    old_dir_name: &str,
    old_id: &str,
    new_id: &str,
  ) -> String {
    let stays = match moved {
      Some(Ok(CacheMove::SharedWithAnotherPack)) => old_dir_name != old_id,
      Some(Ok(_)) => false,
      Some(Err(_)) | None => true,
    };

    if stays { old_dir_name } else { new_id }.to_string()
  }

  /// Returns the name of the folder in `cache_dir` the pack opens its
  /// browser data in, as `PackDataDirs::dir_name_to_open` gives it.
  fn data_dir_name_to_open(
    dirs: &mut PackDataDirs,
    cache_dir: &Path,
    pack_id: &str,
    live_pack_ids: &[String],
  ) -> String {
    dirs.dir_name_to_open(pack_id, live_pack_ids, |name| {
      cache_dir.join(name).exists()
    })
  }

  /// Returns the folder a widget of the pack opens its browser data in,
  /// and writes the record when the pack got a folder of its own.
  async fn data_dir_to_open(&self, pack_id: &str) -> PathBuf {
    let cache_dir = &self.app_settings.webview_cache_dir;
    let live_pack_ids = self.live_pack_ids().await;
    let mut dirs = self.pack_data_dirs.lock().await;
    let before = dirs.clone();

    let dir_name = Self::data_dir_name_to_open(
      &mut dirs,
      cache_dir,
      pack_id,
      &live_pack_ids,
    );

    if *dirs != before {
      self.save_pack_data_dirs(&dirs);
    }

    cache_dir.join(dir_name)
  }

  /// Forgets the browser data folder of a pack that was deleted. The
  /// data itself stays on disk.
  pub async fn forget_pack_data_dir(&self, pack_id: &str) {
    let mut dirs = self.pack_data_dirs.lock().await;
    let before = dirs.clone();

    dirs.forget(pack_id);

    if *dirs != before {
      self.save_pack_data_dirs(&dirs);
    }
  }

  /// Returns the steps that make `widgets`, the open widgets of a renamed
  /// pack, and the pack's browser data follow the rename.
  ///
  /// Every widget is closed before the data is moved, since an open
  /// widget holds the data, and the data is moved before a widget is
  /// opened, since a widget takes its data folder when it opens.
  fn rename_steps(widgets: &[WidgetState]) -> Vec<RenameStep> {
    let close = widgets.iter().map(|widget| RenameStep::Close {
      widget_id: widget.id.clone(),
      window_handle: widget.window_handle,
    });

    let open = Self::distinct_starts(widgets).into_iter().map(
      |(name, open_options, is_preview)| {
        RenameStep::Open(name, open_options, is_preview)
      },
    );

    close
      .chain(std::iter::once(RenameStep::MoveCache))
      .chain(open)
      .collect()
  }

  /// Removes the widgets of the pack `old_id` from `widget_states` and
  /// returns them with `new_id` as their pack.
  fn take_widgets_of_renamed_pack(
    widget_states: &mut HashMap<String, WidgetState>,
    old_id: &str,
    new_id: &str,
  ) -> Vec<WidgetState> {
    let widget_ids = widget_states
      .values()
      .filter(|state| state.pack_id == old_id)
      .map(|state| state.id.clone())
      .collect::<Vec<_>>();

    widget_ids
      .iter()
      .filter_map(|id| widget_states.remove(id))
      .map(|state| WidgetState {
        pack_id: new_id.to_string(),
        ..state
      })
      .collect()
  }

  /// Returns what to open to bring `widgets` back: the name, the open
  /// options and the preview flag of each, once.
  ///
  /// A widget that is open on several monitors has one state per window
  /// but is opened by one call.
  fn distinct_starts(
    widgets: &[WidgetState],
  ) -> Vec<(String, WidgetOpenOptions, bool)> {
    let mut starts = Vec::new();

    for widget in widgets {
      let start = (
        widget.name.clone(),
        widget.open_options.clone(),
        widget.is_preview,
      );

      if !starts.contains(&start) {
        starts.push(start);
      }
    }

    starts
  }

  /// Moves the browser data in the folder `old_id` of `cache_dir` to the
  /// folder `new_id`. `old_id` is the name of the folder the renamed pack
  /// keeps its data in, which is not always the ID it had.
  ///
  /// Data that was left under `new_id` is set aside, not deleted, so that
  /// the renamed pack opens with its own data or with none. No pack owns
  /// such data: `live_pack_ids`, the IDs of all packs after the rename,
  /// held no `new_id` before it.
  ///
  /// Nothing is moved if the ID of another pack is `old_id`, or differs
  /// only in case from `old_id` or `new_id`: where such names are one
  /// folder, that folder can be the other pack's too.
  fn move_pack_cache(
    cache_dir: &Path,
    old_id: &str,
    new_id: &str,
    live_pack_ids: &[String],
  ) -> io::Result<CacheMove> {
    // The renamed pack itself is in `live_pack_ids` as `new_id`.
    let is_shared = live_pack_ids.iter().any(|id| {
      let id_folded = id.to_lowercase();

      id != new_id
        && (id_folded == new_id.to_lowercase()
          || id_folded == old_id.to_lowercase())
    });

    if is_shared {
      return Ok(CacheMove::SharedWithAnotherPack);
    }

    let old_dir = cache_dir.join(old_id);
    let new_dir = cache_dir.join(new_id);

    if new_dir.exists() && !Self::is_same_dir(&old_dir, &new_dir) {
      fs::rename(&new_dir, Self::unused_set_aside_dir(cache_dir, new_id))?;
    }

    if !old_dir.exists() {
      return Ok(CacheMove::NothingToMove);
    }

    fs::rename(old_dir, new_dir).map(|_| CacheMove::Moved)
  }

  /// Whether both paths exist and name one directory.
  fn is_same_dir(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
      (Ok(a), Ok(b)) => a == b,
      _ => false,
    }
  }

  /// Returns the first of `<pack_id>.set-aside-1`, `-2`, ... in
  /// `cache_dir` that does not exist.
  fn unused_set_aside_dir(cache_dir: &Path, pack_id: &str) -> PathBuf {
    (1u32..)
      .map(|n| cache_dir.join(format!("{pack_id}.set-aside-{n}")))
      .find(|dir| !dir.exists())
      .expect("an unused folder name")
  }

  /// Tries `move_pack_cache` up to `attempts` times, `pause` apart, and
  /// returns the first success or the last error.
  fn move_pack_cache_retrying(
    cache_dir: &Path,
    old_id: &str,
    new_id: &str,
    live_pack_ids: &[String],
    attempts: u32,
    pause: Duration,
  ) -> io::Result<CacheMove> {
    let move_once =
      || Self::move_pack_cache(cache_dir, old_id, new_id, live_pack_ids);

    let mut moved = move_once();

    for _ in 1..attempts {
      if moved.is_ok() {
        break;
      }

      std::thread::sleep(pause);
      moved = move_once();
    }

    moved
  }

  /// Clears the cache for all open widgets.
  pub fn clear_cache(&self) {
    for (_, window) in self.app_handle.webview_windows() {
      // Post a message to the service worker for clearing the cache.
      _ = window.eval(
        r"
        if ('serviceWorker' in navigator) {
          navigator.serviceWorker.ready.then(sw => {
            sw.active?.postMessage({ type: 'CLEAR_CACHE' });
          });
        }",
      );
    }
  }

  /// Returns widget states by their widget ID's.
  pub async fn states(&self) -> HashMap<String, WidgetState> {
    self.widget_states.lock().await.clone()
  }

  /// Returns a widget state by its widget ID.
  pub async fn state_by_id(&self, widget_id: &str) -> Option<WidgetState> {
    self.widget_states.lock().await.get(widget_id).cloned()
  }
}

/// Runs `launch` for each item in order. A failure does not stop the
/// items after it.
///
/// Returns an error that names every failure, once all items were tried.
async fn launch_each<T, F, Fut>(
  items: Vec<T>,
  mut launch: F,
) -> anyhow::Result<()>
where
  F: FnMut(T) -> Fut,
  Fut: Future<Output = anyhow::Result<()>>,
{
  let item_count = items.len();
  let mut failures = Vec::new();

  for item in items {
    if let Err(err) = launch(item).await {
      failures.push(format!("{:#}", err));
    }
  }

  if failures.is_empty() {
    return Ok(());
  }

  bail!(
    "{} of {} widgets failed to relaunch: {}",
    failures.len(),
    item_count,
    failures.join("; ")
  )
}

#[cfg(test)]
mod tests {
  use std::fs;

  use super::*;

  fn widget_state(
    id: &str,
    pack_id: &str,
    name: &str,
    is_preview: bool,
  ) -> WidgetState {
    let config: WidgetConfig = serde_json::from_value(serde_json::json!({
      "name": name,
      "htmlPath": "index.html",
      "zOrder": "normal",
      "shownInTaskbar": false,
      "focused": false,
      "resizable": false,
      "transparent": false,
      "presets": [],
    }))
    .unwrap();

    WidgetState {
      id: id.to_string(),
      name: name.to_string(),
      pack_id: pack_id.to_string(),
      is_preview,
      window_handle: None,
      config,
      html_path: PathBuf::from("index.html"),
      open_options: WidgetOpenOptions::Preset("default".to_string()),
    }
  }

  fn widget_states(
    states: Vec<WidgetState>,
  ) -> HashMap<String, WidgetState> {
    states
      .into_iter()
      .map(|state| (state.id.clone(), state))
      .collect()
  }

  /// Creates an empty browser cache directory for one test and returns
  /// its path.
  fn scratch_cache_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
      "zebar-widget-factory-{}-{}",
      std::process::id(),
      name
    ));

    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
  }

  /// Writes `data` as the browser data of the pack `pack_id`.
  fn write_cache(cache_dir: &Path, pack_id: &str, data: &str) {
    fs::create_dir_all(cache_dir.join(pack_id)).unwrap();
    fs::write(cache_dir.join(pack_id).join("data"), data).unwrap();
  }

  fn read_cache(cache_dir: &Path, pack_id: &str) -> Option<String> {
    fs::read_to_string(cache_dir.join(pack_id).join("data")).ok()
  }

  #[test]
  fn open_widgets_of_a_renamed_pack_are_taken_under_its_new_id() {
    let mut states = widget_states(vec![
      widget_state("widget-1", "first", "bar", false),
      widget_state("widget-2", "second", "bar", false),
      widget_state("widget-3", "first", "clock", true),
    ]);

    let mut taken = WidgetFactory::take_widgets_of_renamed_pack(
      &mut states,
      "first",
      "third",
    );
    taken.sort_by(|a, b| a.id.cmp(&b.id));

    let summary = taken
      .iter()
      .map(|state| {
        (
          state.id.as_str(),
          state.pack_id.as_str(),
          state.name.as_str(),
          state.is_preview,
          state.open_options.clone(),
        )
      })
      .collect::<Vec<_>>();

    let preset = WidgetOpenOptions::Preset("default".to_string());

    assert_eq!(
      summary,
      vec![
        ("widget-1", "third", "bar", false, preset.clone()),
        ("widget-3", "third", "clock", true, preset),
      ]
    );

    assert_eq!(states.keys().collect::<Vec<_>>(), vec!["widget-2"]);
    assert_eq!(states["widget-2"].pack_id, "second");
  }

  #[test]
  fn widget_open_on_two_monitors_is_started_once() {
    let widgets = vec![
      widget_state("widget-1", "third", "bar", false),
      widget_state("widget-2", "third", "bar", false),
      widget_state("widget-3", "third", "bar", true),
      widget_state("widget-4", "third", "clock", false),
    ];

    let preset = WidgetOpenOptions::Preset("default".to_string());

    assert_eq!(
      WidgetFactory::distinct_starts(&widgets),
      vec![
        ("bar".to_string(), preset.clone(), false),
        ("bar".to_string(), preset.clone(), true),
        ("clock".to_string(), preset, false),
      ]
    );
  }

  #[test]
  fn rename_of_a_pack_without_open_widgets_takes_none() {
    let mut states = widget_states(vec![widget_state(
      "widget-1", "second", "bar", false,
    )]);

    let taken = WidgetFactory::take_widgets_of_renamed_pack(
      &mut states,
      "first",
      "third",
    );

    assert!(taken.is_empty());
    assert_eq!(states.len(), 1);
  }

  /// The names of the folders in `cache_dir`, sorted.
  fn cache_folders(cache_dir: &Path) -> Vec<String> {
    let mut names = fs::read_dir(cache_dir)
      .unwrap()
      .map(|entry| entry.unwrap().file_name().into_string().unwrap())
      .collect::<Vec<_>>();

    names.sort();
    names
  }

  fn live(pack_ids: &[&str]) -> Vec<String> {
    pack_ids.iter().map(|id| id.to_string()).collect()
  }

  #[test]
  fn rename_closes_every_widget_then_moves_the_cache_then_opens() {
    let widgets = vec![
      widget_state("widget-1", "third", "bar", false),
      widget_state("widget-2", "third", "bar", false),
      widget_state("widget-3", "third", "clock", false),
    ];

    let preset = WidgetOpenOptions::Preset("default".to_string());

    assert_eq!(
      WidgetFactory::rename_steps(&widgets),
      vec![
        RenameStep::Close {
          widget_id: "widget-1".to_string(),
          window_handle: None,
        },
        RenameStep::Close {
          widget_id: "widget-2".to_string(),
          window_handle: None,
        },
        RenameStep::Close {
          widget_id: "widget-3".to_string(),
          window_handle: None,
        },
        RenameStep::MoveCache,
        RenameStep::Open("bar".to_string(), preset.clone(), false),
        RenameStep::Open("clock".to_string(), preset, false),
      ]
    );
  }

  #[test]
  fn rename_of_a_pack_without_open_widgets_only_moves_the_cache() {
    assert_eq!(
      WidgetFactory::rename_steps(&[]),
      vec![RenameStep::MoveCache]
    );
  }

  #[test]
  fn cache_of_a_renamed_pack_moves_to_its_new_id() {
    let cache_dir = scratch_cache_dir("moves");
    write_cache(&cache_dir, "first", "kept");
    write_cache(&cache_dir, "second", "other");

    let moved = WidgetFactory::move_pack_cache(
      &cache_dir,
      "first",
      "third",
      &live(&["second", "third"]),
    )
    .unwrap();

    assert_eq!(moved, CacheMove::Moved);
    assert_eq!(read_cache(&cache_dir, "third").as_deref(), Some("kept"));
    assert_eq!(read_cache(&cache_dir, "second").as_deref(), Some("other"));
    assert_eq!(cache_folders(&cache_dir), vec!["second", "third"]);
  }

  #[test]
  fn rename_of_a_pack_without_a_cache_moves_nothing() {
    let cache_dir = scratch_cache_dir("nothing");

    let moved = WidgetFactory::move_pack_cache(
      &cache_dir,
      "first",
      "third",
      &live(&["third"]),
    )
    .unwrap();

    assert_eq!(moved, CacheMove::NothingToMove);
    assert!(cache_folders(&cache_dir).is_empty());
  }

  #[test]
  fn data_left_under_the_new_id_is_set_aside_for_the_packs_own() {
    let cache_dir = scratch_cache_dir("left-behind");
    write_cache(&cache_dir, "first", "own");
    write_cache(&cache_dir, "third", "left behind");

    let moved = WidgetFactory::move_pack_cache(
      &cache_dir,
      "first",
      "third",
      &live(&["third"]),
    )
    .unwrap();

    assert_eq!(moved, CacheMove::Moved);
    assert_eq!(read_cache(&cache_dir, "third").as_deref(), Some("own"));
    assert_eq!(
      read_cache(&cache_dir, "third.set-aside-1").as_deref(),
      Some("left behind")
    );
    assert_eq!(
      cache_folders(&cache_dir),
      vec!["third", "third.set-aside-1"]
    );
  }

  #[test]
  fn data_left_under_the_new_id_is_set_aside_for_a_pack_without_any() {
    let cache_dir = scratch_cache_dir("left-behind-no-own");
    write_cache(&cache_dir, "third", "left behind");

    let moved = WidgetFactory::move_pack_cache(
      &cache_dir,
      "first",
      "third",
      &live(&["third"]),
    )
    .unwrap();

    assert_eq!(moved, CacheMove::NothingToMove);
    assert_eq!(cache_folders(&cache_dir), vec!["third.set-aside-1"]);
  }

  #[test]
  fn data_set_aside_earlier_is_not_replaced() {
    let cache_dir = scratch_cache_dir("set-aside-twice");
    write_cache(&cache_dir, "first", "own");
    write_cache(&cache_dir, "third", "left behind");
    write_cache(&cache_dir, "third.set-aside-1", "set aside earlier");

    WidgetFactory::move_pack_cache(
      &cache_dir,
      "first",
      "third",
      &live(&["third"]),
    )
    .unwrap();

    assert_eq!(
      read_cache(&cache_dir, "third.set-aside-1").as_deref(),
      Some("set aside earlier")
    );
    assert_eq!(
      read_cache(&cache_dir, "third.set-aside-2").as_deref(),
      Some("left behind")
    );
  }

  /// On Windows, IDs that differ only in case name one folder.
  #[cfg(target_os = "windows")]
  #[test]
  fn rename_that_only_changes_the_case_keeps_the_packs_data() {
    let cache_dir = scratch_cache_dir("case-change");
    write_cache(&cache_dir, "first", "own");

    let moved = WidgetFactory::move_pack_cache(
      &cache_dir,
      "first",
      "FIRST",
      &live(&["FIRST"]),
    )
    .unwrap();

    assert_eq!(moved, CacheMove::Moved);
    assert_eq!(cache_folders(&cache_dir), vec!["FIRST"]);
    assert_eq!(read_cache(&cache_dir, "FIRST").as_deref(), Some("own"));
  }

  #[test]
  fn data_under_the_new_id_that_another_pack_uses_is_left_alone() {
    let cache_dir = scratch_cache_dir("shared-new");
    write_cache(&cache_dir, "first", "of the other pack");
    write_cache(&cache_dir, "second", "own");

    let moved = WidgetFactory::move_pack_cache(
      &cache_dir,
      "second",
      "FIRST",
      &live(&["first", "FIRST"]),
    )
    .unwrap();

    assert_eq!(moved, CacheMove::SharedWithAnotherPack);
    assert_eq!(cache_folders(&cache_dir), vec!["first", "second"]);
    assert_eq!(
      read_cache(&cache_dir, "first").as_deref(),
      Some("of the other pack")
    );
  }

  #[test]
  fn data_is_not_moved_to_an_id_that_another_pack_shares_without_data() {
    let cache_dir = scratch_cache_dir("shared-new-empty");
    write_cache(&cache_dir, "second", "own");

    let moved = WidgetFactory::move_pack_cache(
      &cache_dir,
      "second",
      "FIRST",
      &live(&["first", "FIRST"]),
    )
    .unwrap();

    assert_eq!(moved, CacheMove::SharedWithAnotherPack);
    assert_eq!(cache_folders(&cache_dir), vec!["second"]);
  }

  #[test]
  fn data_that_another_pack_shares_stays_when_the_pack_is_renamed() {
    let cache_dir = scratch_cache_dir("shared-old");
    write_cache(&cache_dir, "first", "shared");

    let moved = WidgetFactory::move_pack_cache(
      &cache_dir,
      "first",
      "third",
      &live(&["FIRST", "third"]),
    )
    .unwrap();

    assert_eq!(moved, CacheMove::SharedWithAnotherPack);
    assert_eq!(cache_folders(&cache_dir), vec!["first"]);
    assert_eq!(read_cache(&cache_dir, "first").as_deref(), Some("shared"));
  }

  /// Opens a file of the pack's cache the way a running browser holds
  /// it: the folder cannot be renamed until the handle is dropped.
  #[cfg(target_os = "windows")]
  fn hold_cache(cache_dir: &Path, pack_id: &str) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;

    fs::OpenOptions::new()
      .read(true)
      .share_mode(0)
      .open(cache_dir.join(pack_id).join("data"))
      .unwrap()
  }

  /// What is told of the pack `first`, renamed to `third`.
  fn told(
    moved: Option<Result<CacheMove, String>>,
    is_recorded: bool,
    dir_exists: bool,
  ) -> Option<PackDataStayed> {
    PackDataStayed::after(
      &moved,
      Path::new("cache"),
      "first",
      "third",
      "first",
      is_recorded,
      dir_exists,
    )
  }

  #[test]
  fn data_that_was_neither_moved_nor_recorded_is_told_with_both_folders() {
    let cache_dir = Path::new("cache");

    assert_eq!(
      told(Some(Err("in use".to_string())), false, true),
      Some(PackDataStayed {
        old_id: "first".to_string(),
        new_id: "third".to_string(),
        old_dir: cache_dir.join("first"),
        old_dir_exists: true,
        new_dir: cache_dir.join("third"),
      })
    );
  }

  #[test]
  fn data_whose_folder_is_gone_is_told_as_not_there() {
    let stayed = told(Some(Err("in use".to_string())), false, false);

    assert_eq!(stayed.map(|stayed| stayed.old_dir_exists), Some(false));
  }

  #[test]
  fn data_whose_folder_is_recorded_is_not_told() {
    assert_eq!(told(Some(Err("in use".to_string())), true, true), None);
  }

  #[test]
  fn data_that_no_failed_move_left_behind_is_not_told() {
    for moved in [
      None,
      Some(Ok(CacheMove::Moved)),
      Some(Ok(CacheMove::NothingToMove)),
      Some(Ok(CacheMove::SharedWithAnotherPack)),
    ] {
      assert_eq!(told(moved, false, true), None);
    }
  }

  #[test]
  fn data_that_stayed_is_sent_with_the_field_names_the_window_reads() {
    let stayed = PackDataStayed {
      old_id: "first".to_string(),
      new_id: "third".to_string(),
      old_dir: PathBuf::from("first-dir"),
      old_dir_exists: true,
      new_dir: PathBuf::from("third-dir"),
    };

    assert_eq!(
      serde_json::to_value(stayed).unwrap(),
      serde_json::json!({
        "oldId": "first",
        "newId": "third",
        "oldDir": "first-dir",
        "oldDirExists": true,
        "newDir": "third-dir",
      })
    );
  }

  #[test]
  fn a_pack_whose_data_was_not_moved_keeps_its_folder() {
    let failed = Some(Err("in use".to_string()));

    for moved in [failed, None] {
      assert_eq!(
        WidgetFactory::data_dir_name_after_rename(
          &moved, "first", "first", "third"
        ),
        "first"
      );
    }
  }

  #[test]
  fn a_pack_whose_move_did_not_fail_uses_the_folder_of_its_new_id() {
    for moved in [
      CacheMove::Moved,
      CacheMove::NothingToMove,
      CacheMove::SharedWithAnotherPack,
    ] {
      assert_eq!(
        WidgetFactory::data_dir_name_after_rename(
          &Some(Ok(moved)),
          "first",
          "first",
          "third"
        ),
        "third"
      );
    }
  }

  #[test]
  fn a_recorded_folder_is_kept_when_another_packs_id_stops_the_move() {
    assert_eq!(
      WidgetFactory::data_dir_name_after_rename(
        &Some(Ok(CacheMove::SharedWithAnotherPack)),
        "first",
        "third",
        "fourth"
      ),
      "first"
    );
  }

  #[test]
  fn no_move_is_tried_onto_the_packs_own_or_another_packs_folder() {
    let mut dirs = PackDataDirs::default();
    dirs.renamed("first", "third", "first");

    let keeps = |old_id, new_id| {
      WidgetFactory::keeps_data_dir_on_rename(&dirs, old_id, new_id)
    };

    assert!(keeps("third", "first"));
    assert!(keeps("second", "first"));
    assert!(!keeps("second", "fourth"));
  }

  #[test]
  fn a_widget_opens_its_data_in_the_folder_of_the_record() {
    let source = source_above_tests();

    assert!(source.contains(
      ".data_directory(self.data_dir_to_open(&widget_pack.id).await)"
    ));
  }

  /// The source of this file above its tests.
  fn source_above_tests() -> &'static str {
    include_str!("widget_factory.rs")
      .split("\nmod tests {")
      .next()
      .unwrap()
  }

  #[test]
  fn follow_tries_the_move_as_often_as_the_constants_say() {
    let follow = source_above_tests()
      .split("async fn move_pack_cache_and_tell")
      .nth(1)
      .unwrap()
      .split("\n  }\n")
      .next()
      .unwrap();

    assert!(follow.contains("CACHE_MOVE_ATTEMPTS,\n"));
    assert!(follow.contains("CACHE_MOVE_PAUSE,\n"));
  }

  #[test]
  fn follow_records_the_folder_and_tells_of_data_it_could_not_record() {
    let follow = source_above_tests()
      .split("async fn move_pack_cache_and_tell")
      .nth(1)
      .and_then(|rest| rest.split("\n  }\n").next())
      .unwrap();

    assert!(follow.contains(
      "dirs.renamed(old_id, new_id, &dir_name);\n      self.save_pack_data_dirs(&dirs)"
    ));
    assert!(follow.contains("PackDataStayed::after(\n"));
    assert!(follow.contains("self.data_stayed_tx.send(stayed)"));
  }

  #[test]
  fn rename_of_a_pack_never_opened_leaves_another_packs_folder() {
    let cache_dir = scratch_cache_dir("never-opened");
    write_cache(&cache_dir, "first", "of the pack third");
    let mut dirs = PackDataDirs::default();
    dirs.renamed("first", "third", "first");

    let from = WidgetFactory::data_dir_name_to_open(
      &mut dirs,
      &cache_dir,
      "first",
      &live(&["third", "fourth"]),
    );
    let moved = WidgetFactory::move_pack_cache(
      &cache_dir,
      &from,
      "fourth",
      &live(&["third", "fourth"]),
    )
    .unwrap();

    assert_eq!(moved, CacheMove::NothingToMove);
    assert_eq!(
      read_cache(&cache_dir, "first").as_deref(),
      Some("of the pack third")
    );
  }

  #[test]
  fn a_record_that_could_not_be_written_is_logged_as_an_error() {
    let save = source_above_tests()
      .split("fn save_pack_data_dirs(")
      .nth(1)
      .and_then(|rest| rest.split("\n  }\n").next())
      .unwrap();

    assert!(save.contains("error!("));
  }

  #[test]
  fn follow_moves_the_folder_the_pack_would_open() {
    let follow = source_above_tests()
      .split("async fn move_pack_cache_and_tell")
      .nth(1)
      .and_then(|rest| rest.split("\n  }\n").next())
      .unwrap();

    assert!(follow.contains("Self::data_dir_name_to_open("));
  }

  #[test]
  fn follow_records_the_folder_before_it_tries_the_move() {
    let follow = source_above_tests()
      .split("async fn move_pack_cache_and_tell")
      .nth(1)
      .and_then(|rest| rest.split("\n  }\n").next())
      .unwrap();

    let before_move =
      follow.split("move_pack_cache_retrying(").next().unwrap();

    assert!(
      before_move.contains("dirs.renamed(old_id, new_id, &old_dir_name);")
    );
    assert!(before_move.contains("self.save_pack_data_dirs(&dirs);"));
  }

  #[test]
  fn a_pack_whose_deletion_failed_after_it_was_gone_is_forgotten_too() {
    let delete = include_str!("commands.rs")
      .split("pub async fn delete_widget_pack(")
      .nth(1)
      .and_then(|rest| rest.split("\n}\n").next())
      .unwrap();

    let before_forget =
      delete.split("forget_pack_data_dir").next().unwrap();

    assert!(!before_forget.contains('?'));
    assert!(before_forget.contains("widget_pack_by_id(&pack_id)"));
  }

  #[test]
  fn deleting_a_pack_forgets_its_data_folder() {
    let delete = include_str!("commands.rs")
      .split("pub async fn delete_widget_pack(")
      .nth(1)
      .and_then(|rest| rest.split("\n}\n").next())
      .unwrap();

    assert!(delete
      .contains("widget_factory.forget_pack_data_dir(&pack_id).await;"));
  }

  #[test]
  fn data_in_use_is_tried_for_ten_seconds() {
    assert_eq!(
      CACHE_MOVE_PAUSE * CACHE_MOVE_ATTEMPTS,
      Duration::from_secs(10)
    );
  }

  #[cfg(target_os = "windows")]
  #[test]
  fn cache_that_stays_in_use_is_left_under_the_old_id() {
    let cache_dir = scratch_cache_dir("in-use");
    write_cache(&cache_dir, "first", "kept");
    let held = hold_cache(&cache_dir, "first");

    let moved = WidgetFactory::move_pack_cache_retrying(
      &cache_dir,
      "first",
      "third",
      &live(&["third"]),
      3,
      Duration::from_millis(10),
    );

    assert!(moved.is_err());
    drop(held);
    assert_eq!(read_cache(&cache_dir, "first").as_deref(), Some("kept"));
    assert_eq!(cache_folders(&cache_dir), vec!["first"]);
  }

  #[cfg(target_os = "windows")]
  #[test]
  fn cache_moves_once_the_browser_lets_go_of_it() {
    let cache_dir = scratch_cache_dir("released");
    write_cache(&cache_dir, "first", "kept");
    let held = hold_cache(&cache_dir, "first");

    let release = std::thread::spawn(move || {
      std::thread::sleep(Duration::from_millis(200));
      drop(held);
    });

    let moved = WidgetFactory::move_pack_cache_retrying(
      &cache_dir,
      "first",
      "third",
      &live(&["third"]),
      200,
      Duration::from_millis(20),
    )
    .unwrap();

    release.join().unwrap();

    assert_eq!(moved, CacheMove::Moved);
    assert_eq!(read_cache(&cache_dir, "third").as_deref(), Some("kept"));
    assert!(!cache_dir.join("first").exists());
  }

  /// Opens every item except the ones named in `failing`, and records
  /// the order in which a launch was tried.
  async fn launch_all_but(
    items: &[&str],
    failing: &[&str],
  ) -> (Vec<String>, anyhow::Result<()>) {
    let tried = std::sync::Mutex::new(Vec::new());

    let res = launch_each(items.to_vec(), |item| {
      tried.lock().unwrap().push(item.to_string());
      let fails = failing.contains(&item);

      async move {
        if fails {
          anyhow::bail!("{} cannot open", item);
        }

        Ok(())
      }
    })
    .await;

    (tried.into_inner().unwrap(), res)
  }

  #[tokio::test]
  async fn a_widget_that_fails_to_relaunch_does_not_stop_the_ones_after_it(
  ) {
    let (tried, _) =
      launch_all_but(&["bar", "clock", "tray"], &["bar"]).await;

    assert_eq!(tried, ["bar", "clock", "tray"]);
  }

  #[tokio::test]
  async fn every_widget_that_failed_to_relaunch_is_named_in_the_error() {
    let (_, res) =
      launch_all_but(&["bar", "clock", "tray"], &["bar", "tray"]).await;

    let message = format!("{:?}", res.unwrap_err());
    assert!(message.contains("2 of 3"), "{message}");
    assert!(message.contains("bar cannot open"), "{message}");
    assert!(message.contains("tray cannot open"), "{message}");
  }

  #[tokio::test]
  async fn relaunch_succeeds_when_every_widget_opens() {
    let (tried, res) = launch_all_but(&["bar", "clock"], &[]).await;

    assert_eq!(tried, ["bar", "clock"]);
    assert!(res.is_ok());
  }

  #[test]
  fn relaunch_by_ids_runs_its_widgets_through_launch_each() {
    let source = include_str!("widget_factory.rs");
    let body = source
      .split("pub async fn relaunch_by_ids(")
      .nth(1)
      .and_then(|rest| rest.split("\n  }\n").next())
      .unwrap();

    assert!(body.contains("launch_each(changed_states, "), "{body}");
    assert!(!body.contains(".await?"), "{body}");
  }
}
