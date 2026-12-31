//! Shared Windows branding for the app window and notification area.

pub const APP_NAME: &str = "RustVoice Desktop";

pub fn app_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../assets/rustvoice-icon.png"))
        .expect("the bundled RustVoice icon must be a valid PNG")
}
