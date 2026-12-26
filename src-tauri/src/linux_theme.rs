//! Light or dark on Linux.
//!
//! WebKitGTK goes dark when the GTK theme's name ends in "-dark", even if the
//! desktop itself is set to light (Tauri only passes on a wish for dark). When
//! the desktop says light, this swaps the name for its light version, in this
//! app only.

use gtk::{gio, glib, prelude::*};
use std::cell::Cell;

thread_local! {
    /// Set while `apply` changes the theme name, which signals a change itself.
    static APPLYING: Cell<bool> = const { Cell::new(false) };
}

/// Applies the desktop's choice now and whenever the GTK theme changes. Call it
/// on the main thread; call `apply` when the desktop's light/dark choice changes.
pub fn start() {
    apply();
    if let Some(s) = gtk::Settings::default() {
        s.connect_gtk_theme_name_notify(|_| apply());
    }
}

pub fn apply() {
    let Some(settings) = gtk::Settings::default() else { return };
    if APPLYING.replace(true) {
        return;
    }
    // Back to the desktop's own theme name before looking at it.
    settings.reset_property("gtk-theme-name");
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if wants_light(color_scheme(), &desktop) {
        let name = settings.gtk_theme_name().unwrap_or_default();
        if let Some(light) = light_name(&name) {
            settings.set_gtk_theme_name(Some(light));
        }
    }
    APPLYING.set(false);
}

/// The desktop's choice from the settings portal: 0 none, 1 dark, 2 light.
fn color_scheme() -> Option<u32> {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()?;
    let reply = bus
        .call_sync(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
            "Read",
            Some(&("org.freedesktop.appearance", "color-scheme").to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
        )
        .ok()?;
    // The number comes wrapped in one or two variants.
    let mut v: glib::Variant = reply.try_child_value(0)?;
    while v.is_type(glib::VariantTy::VARIANT) {
        v = v.as_variant()?;
    }
    v.get()
}

/// GNOME's "Light" is stored as "no preference". Elsewhere (Xfce, Cinnamon) no
/// preference means the GTK theme is the user's choice, so it's left alone.
fn wants_light(scheme: Option<u32>, desktop: &str) -> bool {
    match scheme {
        Some(2) => true,
        Some(0) => desktop.split(':').any(|d| d.eq_ignore_ascii_case("GNOME")),
        _ => false,
    }
}

/// "Yaru-dark" is "Yaru"; `None` for a theme that isn't dark by name.
fn light_name(theme: &str) -> Option<&str> {
    theme.strip_suffix("-dark").or_else(|| theme.strip_suffix("-Dark"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_desktop_wins_over_a_dark_theme_name() {
        assert!(wants_light(Some(2), "KDE"));
        assert!(wants_light(Some(0), "ubuntu:GNOME"));
        assert!(!wants_light(Some(1), "GNOME"));
        // No preference: the GTK theme decides.
        assert!(!wants_light(Some(0), "XFCE"));
        assert!(!wants_light(None, "GNOME"));
    }

    #[test]
    fn finds_the_light_theme() {
        assert_eq!(light_name("Yaru-dark"), Some("Yaru"));
        assert_eq!(light_name("Arc-Dark"), Some("Arc"));
        assert_eq!(light_name("Adwaita"), None);
    }
}
