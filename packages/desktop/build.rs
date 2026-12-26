include!("src/app_commands.rs");

fn main() {
  println!("cargo:rerun-if-changed=src/app_commands.rs");

  tauri_build::try_build(
    tauri_build::Attributes::new().app_manifest(
      tauri_build::AppManifest::new().commands(APP_COMMANDS),
    ),
  )
  .expect("Failed to run the Tauri build script.");
}
