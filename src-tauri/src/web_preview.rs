//! A separate, capability-free window for a local development website.
//! Keep `site-preview` out of every capability and never grant remote origins app IPC.
use std::sync::Mutex;
use tauri::{webview::NewWindowResponse, Manager, Url, WebviewUrl, WebviewWindowBuilder};

const LABEL: &str = "site-preview";
static OPENING: Mutex<()> = Mutex::new(());

fn local_url(text: &str) -> Result<Url, String> {
    let url = Url::parse(text)
        .map_err(|_| "Enter a full local URL, such as http://localhost:3000.".to_string())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Preview requires HTTP or HTTPS without credentials.".into());
    }
    // Inspect the original authority too: URL parsing normalizes numeric host aliases and removes
    // explicit default ports. Accept only the three literal loopback spellings with a named port.
    let authority = text
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or(""))
        .unwrap_or("");
    let (host, port) = authority
        .rsplit_once(':')
        .ok_or("Include the development server's port.")?;
    if !matches!(host, "localhost" | "127.0.0.1" | "[::1]")
        || port.is_empty()
        || !port.bytes().all(|c| c.is_ascii_digit())
        || port.parse::<u16>().ok().filter(|p| *p > 0).is_none()
    {
        return Err("Use localhost, 127.0.0.1 or [::1] with a port from 1 to 65535.".into());
    }
    Ok(url)
}

fn same_origin(candidate: &Url, original: &Url) -> bool {
    candidate.origin() == original.origin()
        && candidate.username().is_empty()
        && candidate.password().is_none()
}

#[tauri::command]
pub async fn open_local_preview(url: String, app: tauri::AppHandle) -> Result<(), String> {
    let url = local_url(&url)?;
    tauri::async_runtime::spawn_blocking(move || {
        let _opening = OPENING.lock().map_err(|_| "Preview window lock failed.")?;
        // A dev build's main app is also served from loopback. It must never be previewed.
        if let Some(main) = app.get_webview_window("main") {
            let main_url = main.url().map_err(|e| e.to_string())?;
            if same_origin(&url, &main_url) {
                return Err("The IDE's own origin cannot be opened as a website preview.".into());
            }
        }
        if let Some(window) = app.get_webview_window(LABEL) {
            if !same_origin(&url, &window.url().map_err(|e| e.to_string())?) {
                return Err(
                    "Close the existing website preview before opening a different origin.".into(),
                );
            }
            window.navigate(url).map_err(|e| e.to_string())?;
            let _ = window.unminimize();
            return window.set_focus().map_err(|e| e.to_string());
        }
        let origin = url.clone();
        WebviewWindowBuilder::new(&app, LABEL, WebviewUrl::External(url))
            .title("Local website preview · AX")
            .inner_size(1100.0, 760.0)
            .incognito(true)
            .on_navigation(move |next| same_origin(next, &origin))
            .on_new_window(|_, _| NewWindowResponse::Deny)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_loopback_ports_and_paths_are_accepted() {
        for url in [
            "http://localhost:3000/page?q=1#x",
            "https://127.0.0.1:443/",
            "http://[::1]:8080/",
        ] {
            assert!(local_url(url).is_ok(), "{url}");
        }
    }
    #[test]
    fn remote_credentials_aliases_and_non_web_urls_are_refused() {
        for url in [
            "http://localhost/",
            "http://localhost:0/",
            "http://localhost:65536/",
            "https://example.com:443/",
            "http://localhost.example.com:3000",
            "http://127.1:3000",
            "http://2130706433:3000",
            "http://user@localhost:3000",
            "http://localhost:3000@evil.test",
            "http://tauri.localhost:3000",
            "tauri://localhost:3000",
            "file:///tmp/index.html",
            "javascript:alert(1)",
            "http://localhost:3000\\@evil.test/",
        ] {
            assert!(local_url(url).is_err(), "{url}");
        }
    }
    #[test]
    fn navigation_stays_on_exact_origin() {
        let original = local_url("http://localhost:3000").unwrap();
        assert!(same_origin(
            &Url::parse("http://localhost:3000/next").unwrap(),
            &original
        ));
        for url in [
            "http://127.0.0.1:3000",
            "http://localhost:3001",
            "https://localhost:3000",
            "http://x@localhost:3000",
            "about:blank",
            "file:///tmp/a",
        ] {
            assert!(!same_origin(&Url::parse(url).unwrap(), &original), "{url}");
        }
    }
}
