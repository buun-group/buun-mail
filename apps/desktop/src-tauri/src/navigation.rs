//! Keeps the app's window on the app's own page. The window shows mail strangers wrote and has no address bar, so a page
//! it was sent to could pass for Buun Mail. Whatever tries to move it (a link the reader missed, a link dropped on the
//! window), the web view asks here first, on every platform, and is refused. Links open in the browser instead, through
//! the opener plugin.

use tauri::plugin::{Builder, TauriPlugin};
use tauri::{Manager as _, Runtime, Url};

/// Where Tauri serves the built app from: a scheme of its own, or on Windows and Android a name only the web view knows.
#[cfg(not(any(windows, target_os = "android")))]
const APP_PAGE: &str = "tauri://localhost";
/// Where Tauri serves the built app from: a scheme of its own, or on Windows and Android a name only the web view knows.
#[cfg(any(windows, target_os = "android"))]
const APP_PAGE: &str = "http://tauri.localhost";

/// The empty page a new frame starts as, such as the one the reader draws a message in.
const EMPTY_PAGE: &str = "about:blank";

/// The plugin that refuses every navigation but the app's own.
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("navigation")
        .on_navigation(|webview, url| {
            let dev = if tauri::is_dev() { webview.config().build.dev_url.as_ref() } else { None };
            is_own_page(url, dev)
        })
        .build()
}

/// True for the app's own pages: the built app, the dev server while developing, and an empty frame.
fn is_own_page(url: &Url, dev: Option<&Url>) -> bool {
    let same_place =
        |page: &Url| url.scheme() == page.scheme() && url.host_str() == page.host_str() && url.port_or_known_default() == page.port_or_known_default();
    url.as_str() == EMPTY_PAGE || Url::parse(APP_PAGE).is_ok_and(|page| same_place(&page)) || dev.is_some_and(same_place)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(address: &str, dev: Option<&str>) -> bool {
        let dev = dev.and_then(|address| Url::parse(address).ok());
        Url::parse(address).is_ok_and(|url| is_own_page(&url, dev.as_ref()))
    }

    #[test]
    fn stays_on_the_app() {
        assert!(allowed(&format!("{APP_PAGE}/"), None));
        assert!(allowed(&format!("{APP_PAGE}/index.html#mail"), None));
        assert!(allowed("about:blank", None));
        assert!(allowed("http://localhost:28600/", Some("http://localhost:28600")));
    }

    #[test]
    fn refuses_every_other_page() {
        for address in [
            "https://attacker.example/",
            "http://attacker.example/",
            "https://tauri.localhost.attacker.example/",
            "http://localhost:28600/",
            "tauri://attacker.example/",
            "data:text/html,<h1>Buun Mail</h1>",
            "file:///etc/hosts",
            "about:blank#x",
        ] {
            assert!(!allowed(address, None), "{address} was let in");
        }
        assert!(!allowed("http://localhost:3000/", Some("http://localhost:28600")));
    }
}
