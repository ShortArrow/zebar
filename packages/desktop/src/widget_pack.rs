use std::{
  collections::HashMap,
  fs::{self},
  path::{Path, PathBuf},
  sync::Arc,
};

use anyhow::Context;
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::{
  app_settings::{AppSettings, AppSettingsValue, VERSION_NUMBER},
  common::{
    instantiate_template, read_and_parse_json, LengthValue, PathExt,
  },
  marketplace_installer::{MarketplaceInstaller, MarketplacePackMetadata},
  pack_set::{PackSet, PackSetChange, PackSetHold},
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetPack {
  /// Unique identifier for the pack.
  pub id: String,

  /// Whether the pack is a local or marketplace pack.
  pub r#type: WidgetPackType,

  /// Deserialized pack config.
  #[serde(flatten)]
  pub config: WidgetPackConfig,

  /// Metadata for the pack (if it's a marketplace pack).
  pub metadata: Option<MarketplacePackMetadata>,

  /// Path to the pack config file.
  pub config_path: PathBuf,

  /// Path to the directory containing the pack config.
  ///
  /// This is the parent directory of `config_path`.
  pub directory_path: PathBuf,
}

impl WidgetPack {
  /// Returns a list of file patterns to include for all widgets in the
  /// pack.
  pub fn include_files(&self) -> Vec<String> {
    self
      .config
      .widgets
      .iter()
      .flat_map(|widget| widget.include_files.clone())
      .collect()
  }
}

/// Deserialized widget pack.
///
/// This is the type of the `zpack.json` file.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetPackConfig {
  /// JSON schema URL to validate the widget pack file.
  #[serde(rename = "$schema")]
  pub schema: Option<String>,

  /// Name of the pack.
  pub name: String,

  /// Version of the pack.
  pub version: String,

  /// Description of the pack.
  #[serde(default)]
  pub description: String,

  /// Tags of the pack.
  #[serde(default)]
  pub tags: Vec<String>,

  /// Preview images of the pack.
  #[serde(default)]
  pub preview_images: Vec<String>,

  /// URL of the repository containing the pack.
  #[serde(default)]
  pub repository_url: String,

  /// Widgets in the pack.
  #[serde(default)]
  pub widgets: Vec<WidgetConfig>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum WidgetPackType {
  Custom,
  Marketplace,
}

/// Deserialized widget config.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetConfig {
  /// Name of the widget.
  pub name: String,

  /// Relative path to entry point HTML file.
  pub html_path: PathBuf,

  /// Whether to show the Tauri window above/below all others.
  pub z_order: ZOrder,

  /// Whether the Tauri window should be shown in the taskbar.
  pub shown_in_taskbar: bool,

  /// Whether the Tauri window should be focused when opened.
  pub focused: bool,

  /// Whether the Tauri window should have resize handles.
  pub resizable: bool,

  /// Whether the Tauri window frame should be transparent.
  pub transparent: bool,

  /// Files to include as part of the widget.
  #[serde(default)]
  pub include_files: Vec<String>,

  /// How network requests should be cached.
  #[serde(default)]
  pub caching: WidgetCaching,

  /// Privileges for the widget.
  #[serde(default)]
  pub privileges: WidgetPrivileges,

  /// Where to place the widget. Add alias for `defaultPlacements` for
  /// compatibility with v2.3.0 and earlier.
  #[serde(alias = "defaultPlacements")]
  pub presets: Vec<WidgetPreset>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ZOrder {
  BottomMost,
  Normal,
  TopMost,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WidgetCaching {
  /// Default duration to cache network resources for (in seconds).
  pub default_duration: u32,

  /// Custom cache rules.
  pub rules: Vec<WidgetCachingRule>,
}

impl Default for WidgetCaching {
  fn default() -> Self {
    Self {
      default_duration: 604800,
      rules: Vec::new(),
    }
  }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetCachingRule {
  /// URL regex pattern to match.
  pub url_regex: String,

  /// Duration to cache the matched requests for (in seconds).
  pub duration: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetPreset {
  #[serde(default = "default_preset_name")]
  pub name: String,

  #[serde(flatten)]
  pub placement: WidgetPlacement,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetPlacement {
  /// Anchor-point of the widget.
  pub anchor: AnchorPoint,

  /// Offset from the anchor-point.
  pub offset_x: LengthValue,

  /// Offset from the anchor-point.
  pub offset_y: LengthValue,

  /// Width of the widget in % or physical pixels.
  pub width: LengthValue,

  /// Height of the widget in % or physical pixels.
  pub height: LengthValue,

  /// Monitor(s) to place the widget on.
  pub monitor_selection: MonitorSelection,

  /// How to reserve space for the widget.
  #[serde(default)]
  pub dock_to_edge: DockConfig,
}

#[derive(
  Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ValueEnum,
)]
#[clap(rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum AnchorPoint {
  TopLeft,
  TopCenter,
  TopRight,
  CenterLeft,
  Center,
  CenterRight,
  BottomLeft,
  BottomCenter,
  BottomRight,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "match", rename_all = "snake_case")]
pub enum MonitorSelection {
  All,
  Primary,
  Secondary,
  Index(usize),
  Name(String),
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetPrivileges {
  /// Shell commands that the widget is allowed to run.
  pub shell_commands: Vec<ShellPrivilege>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellPrivilege {
  /// Program name (if in PATH) or full path to the program.
  pub program: String,

  /// Arguments to pass to the program.
  pub args_regex: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DockConfig {
  /// Whether to dock the widget to the monitor edge and reserve screen
  /// space for it.
  #[serde(default = "default_bool::<false>")]
  pub enabled: bool,

  /// Edge to dock the widget to.
  pub edge: Option<DockEdge>,

  /// Margin to reserve after the widget window. Can be positive or
  /// negative.
  #[serde(default)]
  pub window_margin: LengthValue,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DockEdge {
  Top,
  Bottom,
  Left,
  Right,
}

impl DockEdge {
  pub fn is_horizontal(&self) -> bool {
    matches!(self, Self::Top | Self::Bottom)
  }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateWidgetPackArgs {
  pub name: String,
  pub version: String,
  pub description: String,
  pub tags: Vec<String>,
  pub repository_url: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateWidgetPackArgs {
  pub name: Option<String>,
  pub version: Option<String>,
  pub description: Option<String>,
  pub tags: Option<Vec<String>>,
  pub preview_images: Option<Vec<String>>,
  pub repository_url: Option<String>,
  pub widgets: Option<Vec<WidgetConfig>>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateWidgetConfigArgs {
  pub name: String,
  pub pack_id: String,
  pub template: FrontendTemplate,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontendTemplate {
  ReactBuildless,
  SolidTypescript,
}

#[derive(Debug)]
pub struct WidgetPackManager {
  /// Reference to `AppSettings`.
  app_settings: Arc<AppSettings>,

  /// Reference to `MarketplaceInstaller`.
  marketplace_installer: Arc<MarketplaceInstaller>,

  /// Widget packs by their ID's.
  widget_packs: PackSet,

  _widget_packs_change_rx:
    broadcast::Receiver<HashMap<String, WidgetPack>>,

  pub widget_packs_change_tx:
    broadcast::Sender<HashMap<String, WidgetPack>>,

  _widget_configs_change_rx: broadcast::Receiver<(String, WidgetConfig)>,

  pub widget_configs_change_tx: broadcast::Sender<(String, WidgetConfig)>,
}

/// The rename of a pack that the pack's open widgets have yet to follow.
///
/// While it lives, the packs stay as the rename left them: creating,
/// renaming, deleting, registering and reloading packs wait.
pub struct PackRename {
  pub old_id: String,
  pub new_id: String,
  _packs: PackSetHold,
}

/// A custom pack after an update, with what follows from the update.
struct PackUpdate {
  /// The updated pack.
  pack: WidgetPack,

  /// The app settings to write: `Some` when the update renamed a pack
  /// that the settings open on startup. Its startup configs then name the
  /// new ID, so that the pack's widgets still open on the next startup.
  new_settings: Option<AppSettingsValue>,

  /// The old and the new ID of the pack, if the update renamed it.
  rename: Option<(String, String)>,
}

impl WidgetPackManager {
  /// Reads the pack config files within the config directory.
  ///
  /// Returns a new `WidgetPackManager` instance.
  pub fn new(
    app_settings: Arc<AppSettings>,
    marketplace_installer: Arc<MarketplaceInstaller>,
  ) -> anyhow::Result<Self> {
    let widget_packs =
      Self::read_widget_packs(&app_settings, &marketplace_installer)?;

    let (widget_packs_change_tx, _widget_packs_change_rx) =
      broadcast::channel(16);

    let (widget_configs_change_tx, _widget_configs_change_rx) =
      broadcast::channel(16);

    Ok(Self {
      app_settings,
      marketplace_installer,
      widget_packs: PackSet::new(widget_packs),
      _widget_packs_change_rx,
      widget_packs_change_tx,
      _widget_configs_change_rx,
      widget_configs_change_tx,
    })
  }

  /// Re-evaluates widget packs within the config directory.
  pub async fn reload(&self) -> anyhow::Result<()> {
    // The packs are read once no other change is under way, so that what
    // is read is not older than a change that this one waited for.
    let new_widget_packs = {
      let mut widget_packs = self.widget_packs.change().await;

      let new_widget_packs = Self::read_widget_packs(
        &self.app_settings,
        &self.marketplace_installer,
      )?;

      *widget_packs = new_widget_packs.clone();
      new_widget_packs
    };

    self.widget_packs_change_tx.send(new_widget_packs)?;

    Ok(())
  }

  /// Reads all widget packs from:
  ///  - The user's config directory.
  ///  - The marketplace directory.
  ///
  /// Returns a hashmap of widget pack ID's to `WidgetPack` instances.
  fn read_widget_packs(
    app_settings: &AppSettings,
    marketplace_installer: &MarketplaceInstaller,
  ) -> anyhow::Result<HashMap<String, WidgetPack>> {
    let mut packs = HashMap::new();

    packs
      .extend(Self::read_custom_widget_packs(&app_settings.config_dir)?);

    for metadata in marketplace_installer.installed_packs_metadata()? {
      if let Ok(pack) = Self::read_widget_pack(
        &app_settings
          .marketplace_pack_download_dir(
            &metadata.pack_id,
            &metadata.version,
          )
          .join("zpack.json"),
        Some(&metadata),
      ) {
        packs.insert(metadata.pack_id.clone(), pack);
      } else {
        tracing::warn!(
          "Skipping marketplace pack at '{}' because it is invalid.",
          metadata.pack_id
        );
      }
    }

    Ok(packs)
  }

  /// Finds all valid widget packs within the user's config directory.
  ///
  /// Widget packs are at the 2nd-level of the config directory
  /// (i.e. `<CONFIG_DIR>/*/zpack.json`).
  ///
  /// Returns a hashmap of widget pack ID's to `WidgetPack` instances.
  fn read_custom_widget_packs(
    config_dir: &Path,
  ) -> anyhow::Result<HashMap<String, WidgetPack>> {
    // Get paths to the subdirectories within the config directory.
    let pack_dirs = fs::read_dir(config_dir)
      .with_context(|| {
        format!(
          "Failed to read config directory: {}",
          config_dir.display()
        )
      })?
      .filter_map(|entry| Some(entry.ok()?.path()))
      .filter(|path| path.is_dir());

    let mut packs = HashMap::new();

    // Parse the found config files.
    for pack_dir in pack_dirs {
      let pack_config_path = pack_dir.join("zpack.json");

      if !pack_config_path.exists() {
        warn!(
          "Skipping subdirectory at '{}' because it has no `zpack.json` file.",
          pack_dir.display()
        );

        continue;
      }

      match Self::read_widget_pack(&pack_config_path, None) {
        Ok(pack) => {
          tracing::info!(
            "Found valid widget pack at: {}",
            pack_dir.display()
          );

          packs.insert(pack.id.clone(), pack);
        }
        Err(err) => {
          error!("{:?}", err);
        }
      }
    }

    Ok(packs)
  }

  /// Reads a widget pack from a directory. Expects the pack config
  /// file (`zpack.json`) to be present.
  ///
  /// Returns a `WidgetPack` instance.
  pub fn read_widget_pack(
    config_path: &Path,
    metadata: Option<&MarketplacePackMetadata>,
  ) -> anyhow::Result<WidgetPack> {
    let pack_config = read_and_parse_json::<WidgetPackConfig>(config_path)
      .map_err(|err| {
        anyhow::anyhow!(
          "Failed to parse widget pack at '{}': {:?}",
          config_path.display(),
          err
        )
      })?;

    let pack_dir = config_path.parent().with_context(|| {
      format!(
        "Invalid widget pack config path: {}.",
        config_path.display()
      )
    })?;

    let pack = WidgetPack {
      id: match metadata {
        Some(metadata) => metadata.pack_id.clone(),
        None => pack_config.name.to_string(),
      },
      r#type: match metadata {
        Some(_) => WidgetPackType::Marketplace,
        None => WidgetPackType::Custom,
      },
      config_path: config_path.canonicalize_pretty()?,
      directory_path: pack_dir.canonicalize_pretty()?,
      config: pack_config,
      metadata: metadata.cloned(),
    };

    Ok(pack)
  }

  /// Returns all widget packs as a hashmap.
  pub async fn widget_packs(&self) -> HashMap<String, WidgetPack> {
    self.widget_packs.snapshot().await
  }

  /// Finds a widget pack by ID.
  pub async fn widget_pack_by_id(
    &self,
    pack_id: &str,
  ) -> Option<WidgetPack> {
    let widget_packs = self.widget_packs.snapshot().await;
    widget_packs.get(pack_id).cloned()
  }

  /// Returns the custom pack `pack_id` of `widget_packs`.
  ///
  /// Returns an error if the widget pack is not found or is not a
  /// custom pack.
  fn custom_pack_in(
    widget_packs: &HashMap<String, WidgetPack>,
    pack_id: &str,
  ) -> anyhow::Result<WidgetPack> {
    widget_packs
      .get(pack_id)
      .filter(|pack| pack.r#type == WidgetPackType::Custom)
      .cloned()
      .context(format!("Custom widget pack not found: {}", pack_id))
  }

  /// Updates the widget config for the given pack and widget name.
  pub async fn update_widget_config(
    &self,
    pack_id: &str,
    widget_name: &str,
    new_config: WidgetConfig,
  ) -> anyhow::Result<WidgetConfig> {
    tracing::info!("Updating widget config for {}.", widget_name);

    // Update the pack config to persist changes to disk.
    self
      .edit_widgets(pack_id, |pack| {
        Self::widgets_with_replaced(pack, widget_name, new_config.clone())
      })
      .await?;

    // Emit the changed config.
    self
      .widget_configs_change_tx
      .send((pack_id.to_string(), new_config.clone()))?;

    Ok(new_config)
  }

  /// Returns the widgets of `pack` with the widget `widget_name` replaced
  /// by `new_config`.
  fn widgets_with_replaced(
    pack: &WidgetPack,
    widget_name: &str,
    new_config: WidgetConfig,
  ) -> anyhow::Result<Vec<WidgetConfig>> {
    let mut widgets = pack.config.widgets.clone();
    let widget_index = widgets
      .iter()
      .position(|w| w.name == widget_name)
      .context(format!("Widget config not found for {}.", widget_name))?;

    widgets[widget_index] = new_config;

    Ok(widgets)
  }

  /// Returns the widgets of `pack` without the widget `widget_name`.
  fn widgets_without(
    pack: &WidgetPack,
    widget_name: &str,
  ) -> Vec<WidgetConfig> {
    let mut widgets = pack.config.widgets.clone();
    widgets.retain(|widget| widget.name != widget_name);
    widgets
  }

  /// Replaces the widgets of the custom pack `pack_id` with what `edit`
  /// makes of the pack, and broadcasts the packs.
  async fn edit_widgets(
    &self,
    pack_id: &str,
    edit: impl FnOnce(&WidgetPack) -> anyhow::Result<Vec<WidgetConfig>>,
  ) -> anyhow::Result<()> {
    let widget_packs =
      Self::edit_widgets_in(&self.widget_packs, pack_id, edit).await?;

    // Broadcast the change.
    let _ = self.widget_packs_change_tx.send(widget_packs.clone());

    Ok(())
  }

  /// Replaces the widgets of the custom pack `pack_id` in `pack_set` with
  /// what `edit` makes of the pack, and writes the pack's config file.
  ///
  /// `edit` is given the pack as it is once no other change is under
  /// way, so that an edit that waited keeps what the changes before it
  /// saved. Returns the packs, still open for the change.
  async fn edit_widgets_in<'a>(
    pack_set: &'a PackSet,
    pack_id: &str,
    edit: impl FnOnce(&WidgetPack) -> anyhow::Result<Vec<WidgetConfig>>,
  ) -> anyhow::Result<PackSetChange<'a>> {
    let mut widget_packs = pack_set.change().await;

    let pack = Self::custom_pack_in(&widget_packs, pack_id)?;
    let widgets = edit(&pack)?;

    Self::update_pack_in(
      &mut widget_packs,
      pack_id,
      UpdateWidgetPackArgs {
        widgets: Some(widgets),
        ..Default::default()
      },
    )?;

    Ok(widget_packs)
  }

  /// Creates a new widget pack.
  pub async fn create_widget_pack(
    &self,
    args: CreateWidgetPackArgs,
  ) -> anyhow::Result<WidgetPack> {
    let template_dir =
      self.app_settings.template_dir(Path::new("pack-template"))?;

    let mut widget_packs = self.widget_packs.change().await;

    let pack = Self::create_pack_in(
      &mut widget_packs,
      &template_dir,
      &self.app_settings.config_dir,
      args,
    )?;

    // Broadcast the change.
    let _ = self.widget_packs_change_tx.send(widget_packs.clone());

    Ok(pack)
  }

  /// Creates a pack directory under `config_dir` from the template at
  /// `template_dir` and adds the pack to `widget_packs`.
  fn create_pack_in(
    widget_packs: &mut HashMap<String, WidgetPack>,
    template_dir: &Path,
    config_dir: &Path,
    args: CreateWidgetPackArgs,
  ) -> anyhow::Result<WidgetPack> {
    Self::ensure_name_is_unused(widget_packs, &args.name)?;

    let pack_dir = config_dir.join(&args.name);

    let mut context = tera::Context::new();
    context.insert("PACK_NAME", &args.name);
    context.insert("PACK_VERSION", &args.version);
    context.insert("PACK_DESCRIPTION", &args.description);
    context.insert("PACK_TAGS", &args.tags);
    context.insert("REPOSITORY_URL", &args.repository_url);
    context.insert("ZEBAR_VERSION", &VERSION_NUMBER.to_string());

    instantiate_template(template_dir, &pack_dir, &context)?;

    // Initialize git repository. Ignore errors (in case Git is not
    // installed).
    let _ = std::process::Command::new("git")
      .arg("init")
      .current_dir(&pack_dir)
      .output();

    let pack = Self::read_widget_pack(&pack_dir.join("zpack.json"), None)?;

    widget_packs.insert(pack.id.clone(), pack.clone());

    Ok(pack)
  }

  /// Returns an error if a pack in `widget_packs` has the ID `name`.
  ///
  /// A custom pack's ID is its name, so a second pack of that name would
  /// take the first one's place in the map.
  fn ensure_name_is_unused(
    widget_packs: &HashMap<String, WidgetPack>,
    name: &str,
  ) -> anyhow::Result<()> {
    if let Some(pack) = widget_packs.get(name) {
      anyhow::bail!(
        "The name {} is used by the pack at {}. Choose another name.",
        name,
        pack.directory_path.display()
      );
    }

    Ok(())
  }

  /// Updates a widget pack.
  ///
  /// Returns the updated pack and, if the update renamed it, the rename
  /// for the pack's open widgets to follow.
  pub async fn update_widget_pack(
    &self,
    pack_id: &str,
    args: UpdateWidgetPackArgs,
  ) -> anyhow::Result<(WidgetPack, Option<PackRename>)> {
    // The settings are read once no other change is under way, so that a
    // change made to them while this one waited is kept.
    let mut widget_packs = self.widget_packs.change().await;
    let settings = self.app_settings.value.lock().await.clone();

    let PackUpdate {
      pack,
      new_settings,
      rename,
    } = Self::update_pack_and_startup_in(
      &mut widget_packs,
      &settings,
      pack_id,
      args,
    )?;

    // Broadcast the change.
    let _ = self.widget_packs_change_tx.send(widget_packs.clone());

    let packs = widget_packs.keep_held();

    if let Some(new_settings) = new_settings {
      self.app_settings.write_settings(new_settings).await?;
    }

    let rename = rename.map(|(old_id, new_id)| PackRename {
      old_id,
      new_id,
      _packs: packs,
    });

    Ok((pack, rename))
  }

  /// Applies `args` to the custom pack `pack_id` as `update_pack_in`
  /// does, and returns with the pack what follows from the update.
  fn update_pack_and_startup_in(
    widget_packs: &mut HashMap<String, WidgetPack>,
    settings: &AppSettingsValue,
    pack_id: &str,
    args: UpdateWidgetPackArgs,
  ) -> anyhow::Result<PackUpdate> {
    let pack = Self::update_pack_in(widget_packs, pack_id, args)?;
    let new_settings = settings.with_pack_renamed(pack_id, &pack.id);
    let is_renamed = pack.id != pack_id;
    let rename =
      is_renamed.then(|| (pack_id.to_string(), pack.id.clone()));

    Ok(PackUpdate {
      pack,
      new_settings,
      rename,
    })
  }

  /// Applies `args` to the custom pack `pack_id` in `widget_packs` and
  /// writes the result to the pack's config file.
  fn update_pack_in(
    widget_packs: &mut HashMap<String, WidgetPack>,
    pack_id: &str,
    args: UpdateWidgetPackArgs,
  ) -> anyhow::Result<WidgetPack> {
    let mut pack = Self::custom_pack_in(widget_packs, pack_id)?;

    if let Some(new_name) = args.name.as_deref() {
      if new_name != pack_id {
        Self::ensure_name_is_unused(widget_packs, new_name)?;
      }
    }

    // Update pack config fields.
    pack.config.name = args.name.clone().unwrap_or(pack.config.name);
    pack.config.version = args.version.unwrap_or(pack.config.version);
    pack.config.description =
      args.description.unwrap_or(pack.config.description);
    pack.config.tags = args.tags.unwrap_or(pack.config.tags);
    pack.config.preview_images =
      args.preview_images.unwrap_or(pack.config.preview_images);
    pack.config.repository_url =
      args.repository_url.unwrap_or(pack.config.repository_url);
    pack.config.widgets = args.widgets.unwrap_or(pack.config.widgets);

    // Write the updated pack config to file.
    fs::write(
      &pack.config_path,
      serde_json::to_string_pretty(&pack.config)? + "\n",
    )?;

    // Update the pack ID and remove the old entry if a new name is
    // provided.
    if let Some(new_name) = args.name {
      pack.id = new_name;
      widget_packs.remove(pack_id);
    }

    widget_packs.insert(pack.id.clone(), pack.clone());

    Ok(pack)
  }

  /// Deletes a widget pack.
  ///
  /// Removes the pack directory and all its contents.
  pub async fn delete_widget_pack(
    &self,
    pack_id: &str,
  ) -> anyhow::Result<()> {
    // The pack's files are removed once no other change is under way.
    {
      let mut widget_packs = self.widget_packs.change().await;

      let pack = widget_packs
        .get(pack_id)
        .cloned()
        .with_context(|| format!("Widget pack not found: {}", pack_id))?;

      match pack.r#type {
        WidgetPackType::Custom => {
          // Remove the directory with all widget files.
          fs::remove_dir_all(&pack.directory_path)?;
        }
        WidgetPackType::Marketplace => {
          self.marketplace_installer.delete_metadata(pack_id)?;
        }
      }

      // Remove the pack from state.
      widget_packs.remove(pack_id);

      // Broadcast the change.
      let _ = self.widget_packs_change_tx.send(widget_packs.clone());
    }

    // Remove startup configs for the removed pack.
    self
      .app_settings
      .remove_startup_config(pack_id, None, None)
      .await?;

    // TODO: Kill active widget instances from the removed pack.

    Ok(())
  }

  /// Creates a new widget from a template.
  ///
  /// Adds a new entry to the pack config and copies the appropriate
  /// frontend template (e.g. React, Solid) to the widget's sub-directory.
  pub async fn create_widget_config(
    &self,
    args: CreateWidgetConfigArgs,
  ) -> anyhow::Result<WidgetConfig> {
    let template_path = match args.template {
      FrontendTemplate::ReactBuildless => {
        "widget-templates/react-buildless"
      }
      FrontendTemplate::SolidTypescript => "widget-templates/solid-ts",
    };

    let mut context = tera::Context::new();
    context.insert("WIDGET_NAME", &args.name);
    context.insert("ZEBAR_VERSION", &VERSION_NUMBER.to_string());

    let widget_config = WidgetConfig {
      name: args.name.clone(),
      html_path: match args.template {
        FrontendTemplate::ReactBuildless => {
          format!("{}/index.html", args.name).into()
        }
        FrontendTemplate::SolidTypescript => {
          format!("{}/dist/index.html", args.name).into()
        }
      },
      z_order: ZOrder::Normal,
      shown_in_taskbar: false,
      focused: false,
      resizable: false,
      transparent: false,
      include_files: match args.template {
        FrontendTemplate::ReactBuildless => {
          vec![format!("{}/**", args.name)]
        }
        FrontendTemplate::SolidTypescript => {
          vec![format!("{}/dist/**", args.name)]
        }
      },
      caching: WidgetCaching::default(),
      privileges: WidgetPrivileges::default(),
      presets: vec![WidgetPreset {
        name: "default".to_string(),
        placement: WidgetPlacement {
          anchor: AnchorPoint::TopLeft,
          offset_x: "0px".parse()?,
          offset_y: "0px".parse()?,
          width: "100%".parse()?,
          height: "40px".parse()?,
          monitor_selection: MonitorSelection::All,
          dock_to_edge: DockConfig::default(),
        },
      }],
    };

    // Copy the template and add the widget to the pack config.
    self
      .edit_widgets(&args.pack_id, |pack| {
        self.app_settings.init_template(
          Path::new(template_path),
          &pack.directory_path.join(&args.name),
          &context,
        )?;

        let mut widgets = pack.config.widgets.clone();
        widgets.push(widget_config.clone());

        Ok(widgets)
      })
      .await?;

    Ok(widget_config)
  }

  /// Deletes a widget from a pack.
  ///
  /// Removes the entry from the pack config and deletes the widget's
  /// sub-directory.
  pub async fn delete_widget_config(
    &self,
    pack_id: &str,
    widget_name: &str,
  ) -> anyhow::Result<()> {
    // Remove widget from pack config.
    self
      .edit_widgets(pack_id, |pack| {
        Ok(Self::widgets_without(pack, widget_name))
      })
      .await
  }

  /// Registers a newly installed widget pack.
  pub async fn register_widget_pack(&self, pack: WidgetPack) {
    let mut widget_packs = self.widget_packs.change().await;
    widget_packs.insert(pack.id.clone(), pack);

    // Broadcast the change.
    let _ = self.widget_packs_change_tx.send(widget_packs.clone());
  }
}

/// Helper function for setting a default value for a boolean field.
const fn default_bool<const V: bool>() -> bool {
  V
}

/// Helper function for setting the default value for a
/// `WidgetPreset::name` field.
fn default_preset_name() -> String {
  "default".into()
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::app_settings::StartupConfig;

  /// Creates an empty config directory for one test and returns its
  /// path.
  fn scratch_config_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
      "zebar-widget-pack-{}-{}",
      std::process::id(),
      name
    ));

    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
  }

  /// Writes a pack named `name` into `config_dir/folder` and adds it to
  /// `widget_packs`.
  fn add_pack(
    widget_packs: &mut HashMap<String, WidgetPack>,
    config_dir: &Path,
    folder: &str,
    name: &str,
  ) -> WidgetPack {
    let pack_dir = config_dir.join(folder);
    let config_path = pack_dir.join("zpack.json");

    fs::create_dir_all(&pack_dir).unwrap();
    fs::write(
      &config_path,
      format!(r#"{{ "name": "{name}", "version": "0.0.0" }}"#),
    )
    .unwrap();

    let pack =
      WidgetPackManager::read_widget_pack(&config_path, None).unwrap();

    widget_packs.insert(pack.id.clone(), pack.clone());
    pack
  }

  fn rename_to(name: &str) -> UpdateWidgetPackArgs {
    UpdateWidgetPackArgs {
      name: Some(name.to_string()),
      ..Default::default()
    }
  }

  fn create_args(name: &str) -> CreateWidgetPackArgs {
    CreateWidgetPackArgs {
      name: name.to_string(),
      version: "0.0.0".to_string(),
      description: String::new(),
      tags: Vec::new(),
      repository_url: String::new(),
    }
  }

  fn widget(name: &str) -> WidgetConfig {
    WidgetConfig {
      name: name.to_string(),
      html_path: format!("{name}/index.html").into(),
      z_order: ZOrder::Normal,
      shown_in_taskbar: false,
      focused: false,
      resizable: false,
      transparent: false,
      include_files: Vec::new(),
      caching: WidgetCaching::default(),
      privileges: WidgetPrivileges::default(),
      presets: Vec::new(),
    }
  }

  /// The widget `name` after an edit that sets it to take the focus.
  fn focused(name: &str) -> WidgetConfig {
    WidgetConfig {
      focused: true,
      ..widget(name)
    }
  }

  /// Returns a pack set whose pack `first` has the widgets `bar` and
  /// `clock`, and the path of that pack's config file.
  fn pack_set_with_two_widgets(
    test_name: &str,
  ) -> (Arc<PackSet>, PathBuf) {
    let config_dir = scratch_config_dir(test_name);
    let mut widget_packs = HashMap::new();
    let pack = add_pack(&mut widget_packs, &config_dir, "first", "first");

    WidgetPackManager::update_pack_in(
      &mut widget_packs,
      "first",
      UpdateWidgetPackArgs {
        widgets: Some(vec![widget("bar"), widget("clock")]),
        ..Default::default()
      },
    )
    .unwrap();

    (Arc::new(PackSet::new(widget_packs)), pack.config_path)
  }

  /// Starts an edit of the widgets of the pack `first`.
  fn start_edit(
    pack_set: &Arc<PackSet>,
    edit: impl FnOnce(&WidgetPack) -> anyhow::Result<Vec<WidgetConfig>>
      + Send
      + 'static,
  ) -> tokio::task::JoinHandle<anyhow::Result<()>> {
    let pack_set = pack_set.clone();

    tokio::spawn(async move {
      WidgetPackManager::edit_widgets_in(&pack_set, "first", edit)
        .await
        .map(|_| ())
    })
  }

  /// Gives the started `edits` the time to reach their wait for the hold,
  /// lets the hold go, and waits for the edits to end.
  async fn end_hold_once_edits_wait(
    hold: crate::pack_set::PackSetHold,
    edits: Vec<tokio::task::JoinHandle<anyhow::Result<()>>>,
  ) {
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(edits.iter().all(|edit| !edit.is_finished()));

    drop(hold);

    for edit in edits {
      edit.await.unwrap().unwrap();
    }
  }

  /// The widgets of the pack `first`, in `pack_set` and in its config
  /// file. Fails if the two differ.
  async fn widgets_of_first(
    pack_set: &PackSet,
    config_path: &Path,
  ) -> Vec<WidgetConfig> {
    let in_set = pack_set.snapshot().await["first"].config.widgets.clone();
    let in_file = WidgetPackManager::read_widget_pack(config_path, None)
      .unwrap()
      .config
      .widgets;

    assert_eq!(in_set, in_file);
    in_set
  }

  #[tokio::test]
  async fn two_widget_saves_that_waited_for_one_hold_are_both_kept() {
    let (pack_set, config_path) = pack_set_with_two_widgets("two-saves");
    let hold = pack_set.change().await.keep_held();

    let edits = vec![
      start_edit(&pack_set, |pack| {
        WidgetPackManager::widgets_with_replaced(
          pack,
          "bar",
          focused("bar"),
        )
      }),
      start_edit(&pack_set, |pack| {
        WidgetPackManager::widgets_with_replaced(
          pack,
          "clock",
          focused("clock"),
        )
      }),
    ];

    end_hold_once_edits_wait(hold, edits).await;

    assert_eq!(
      widgets_of_first(&pack_set, &config_path).await,
      vec![focused("bar"), focused("clock")]
    );
  }

  #[tokio::test]
  async fn widget_save_is_kept_by_a_delete_that_waited_behind_it() {
    let (pack_set, config_path) = pack_set_with_two_widgets("save-delete");
    let hold = pack_set.change().await.keep_held();

    let edits = vec![
      start_edit(&pack_set, |pack| {
        WidgetPackManager::widgets_with_replaced(
          pack,
          "bar",
          focused("bar"),
        )
      }),
      start_edit(&pack_set, |pack| {
        Ok(WidgetPackManager::widgets_without(pack, "clock"))
      }),
    ];

    end_hold_once_edits_wait(hold, edits).await;

    assert_eq!(
      widgets_of_first(&pack_set, &config_path).await,
      vec![focused("bar")]
    );
  }

  #[tokio::test]
  async fn widget_save_is_kept_by_a_new_widget_that_waited_behind_it() {
    let (pack_set, config_path) = pack_set_with_two_widgets("save-add");
    let hold = pack_set.change().await.keep_held();

    let edits = vec![
      start_edit(&pack_set, |pack| {
        WidgetPackManager::widgets_with_replaced(
          pack,
          "bar",
          focused("bar"),
        )
      }),
      start_edit(&pack_set, |pack| {
        let mut widgets = pack.config.widgets.clone();
        widgets.push(widget("tray"));
        Ok(widgets)
      }),
    ];

    end_hold_once_edits_wait(hold, edits).await;

    assert_eq!(
      widgets_of_first(&pack_set, &config_path).await,
      vec![focused("bar"), widget("clock"), widget("tray")]
    );
  }

  /// The pack template that ships with the app.
  fn bundled_pack_template() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
      .join("../../resources/templates/pack-template")
  }

  fn startup_settings(packs: &[&str]) -> AppSettingsValue {
    AppSettingsValue {
      schema: None,
      startup_configs: packs
        .iter()
        .map(|pack| StartupConfig {
          pack: pack.to_string(),
          widget: "bar".into(),
          preset: "default".into(),
        })
        .collect(),
    }
  }

  fn startup_packs(settings: &AppSettingsValue) -> Vec<&str> {
    settings
      .startup_configs
      .iter()
      .map(|config| config.pack.as_str())
      .collect()
  }

  #[test]
  fn rename_gives_the_startup_configs_of_the_pack_its_new_name() {
    let config_dir = scratch_config_dir("rename-startup");
    let mut widget_packs = HashMap::new();
    add_pack(&mut widget_packs, &config_dir, "first", "first");

    let update = WidgetPackManager::update_pack_and_startup_in(
      &mut widget_packs,
      &startup_settings(&["first", "second"]),
      "first",
      rename_to("third"),
    )
    .unwrap();

    assert_eq!(update.pack.id, "third");
    assert_eq!(
      startup_packs(&update.new_settings.unwrap()),
      vec!["third", "second"]
    );
  }

  #[test]
  fn rename_is_reported_with_the_old_and_the_new_id() {
    let config_dir = scratch_config_dir("rename-reported");
    let mut widget_packs = HashMap::new();
    add_pack(&mut widget_packs, &config_dir, "first", "first");

    let update = WidgetPackManager::update_pack_and_startup_in(
      &mut widget_packs,
      &startup_settings(&[]),
      "first",
      rename_to("third"),
    )
    .unwrap();

    assert_eq!(
      update.rename,
      Some(("first".to_string(), "third".to_string()))
    );
  }

  #[test]
  fn update_that_keeps_the_name_reports_no_rename() {
    let config_dir = scratch_config_dir("no-rename-reported");
    let mut widget_packs = HashMap::new();
    add_pack(&mut widget_packs, &config_dir, "first", "first");

    let update = WidgetPackManager::update_pack_and_startup_in(
      &mut widget_packs,
      &startup_settings(&["first"]),
      "first",
      UpdateWidgetPackArgs {
        description: Some("changed".to_string()),
        ..Default::default()
      },
    )
    .unwrap();

    assert_eq!(update.rename, None);
  }

  #[test]
  fn update_that_keeps_the_name_leaves_the_settings_unwritten() {
    let config_dir = scratch_config_dir("startup-same-name");
    let mut widget_packs = HashMap::new();
    add_pack(&mut widget_packs, &config_dir, "first", "first");

    let update = WidgetPackManager::update_pack_and_startup_in(
      &mut widget_packs,
      &startup_settings(&["first", "second"]),
      "first",
      rename_to("first"),
    )
    .unwrap();

    assert!(update.new_settings.is_none());
  }

  #[test]
  fn refused_rename_leaves_the_startup_configs_as_they_were() {
    let config_dir = scratch_config_dir("startup-refused");
    let mut widget_packs = HashMap::new();
    add_pack(&mut widget_packs, &config_dir, "first", "first");
    add_pack(&mut widget_packs, &config_dir, "second", "second");

    let result = WidgetPackManager::update_pack_and_startup_in(
      &mut widget_packs,
      &startup_settings(&["first", "second"]),
      "first",
      rename_to("second"),
    );

    assert!(result.is_err());
  }

  #[test]
  fn rename_to_an_unused_name_moves_the_pack_to_that_id() {
    let config_dir = scratch_config_dir("rename-unused");
    let mut widget_packs = HashMap::new();
    let first = add_pack(&mut widget_packs, &config_dir, "first", "first");

    let renamed = WidgetPackManager::update_pack_in(
      &mut widget_packs,
      "first",
      rename_to("third"),
    )
    .unwrap();

    assert_eq!(renamed.id, "third");
    assert!(!widget_packs.contains_key("first"));
    assert_eq!(widget_packs["third"].directory_path, first.directory_path);
    assert!(fs::read_to_string(&first.config_path)
      .unwrap()
      .contains(r#""name": "third""#));
  }

  #[test]
  fn update_that_sends_the_packs_own_name_is_saved() {
    let config_dir = scratch_config_dir("same-name");
    let mut widget_packs = HashMap::new();
    let first = add_pack(&mut widget_packs, &config_dir, "first", "first");

    WidgetPackManager::update_pack_in(
      &mut widget_packs,
      "first",
      UpdateWidgetPackArgs {
        name: Some("first".to_string()),
        description: Some("changed".to_string()),
        ..Default::default()
      },
    )
    .unwrap();

    assert_eq!(widget_packs["first"].config.description, "changed");
    assert!(fs::read_to_string(&first.config_path)
      .unwrap()
      .contains(r#""description": "changed""#));
  }

  #[test]
  fn rename_to_another_packs_name_is_refused_and_changes_nothing() {
    let config_dir = scratch_config_dir("rename-taken");
    let mut widget_packs = HashMap::new();
    let first = add_pack(&mut widget_packs, &config_dir, "first", "first");
    let second =
      add_pack(&mut widget_packs, &config_dir, "second", "second");
    let first_file = fs::read(&first.config_path).unwrap();

    let result = WidgetPackManager::update_pack_in(
      &mut widget_packs,
      "first",
      rename_to("second"),
    );

    let message = result.unwrap_err().to_string();
    assert!(message.contains("second"));
    assert!(message.contains("Choose another name."));
    assert_eq!(fs::read(&first.config_path).unwrap(), first_file);
    assert_eq!(widget_packs["first"].directory_path, first.directory_path);
    assert_eq!(
      widget_packs["second"].directory_path,
      second.directory_path
    );
  }

  #[test]
  fn create_makes_a_pack_from_the_bundled_template() {
    let config_dir = scratch_config_dir("create");
    let mut widget_packs = HashMap::new();

    let pack = WidgetPackManager::create_pack_in(
      &mut widget_packs,
      &bundled_pack_template(),
      &config_dir,
      create_args("fresh"),
    )
    .unwrap();

    assert_eq!(pack.id, "fresh");
    assert!(config_dir.join("fresh").join("zpack.json").exists());
    assert_eq!(widget_packs["fresh"].directory_path, pack.directory_path);
  }

  #[test]
  fn create_with_the_name_of_a_pack_in_another_folder_is_refused() {
    let config_dir = scratch_config_dir("create-taken");
    let mut widget_packs = HashMap::new();
    let renamed =
      add_pack(&mut widget_packs, &config_dir, "first", "second");

    let result = WidgetPackManager::create_pack_in(
      &mut widget_packs,
      &bundled_pack_template(),
      &config_dir,
      create_args("second"),
    );

    let message = result.unwrap_err().to_string();
    assert!(message.contains("second"));
    assert!(message.contains("Choose another name."));
    assert!(!config_dir.join("second").exists());
    assert_eq!(
      widget_packs["second"].directory_path,
      renamed.directory_path
    );
  }
}
