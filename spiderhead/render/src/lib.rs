//! Headless rendering through CDP to an installed Chrome (`chromiumoxide`).
//!
//! No Node or Playwright: the JS render path drives the locally installed Chrome over the DevTools protocol.
//! The static crawl is unchanged; rendering folds the DOM back into the page record afterwards (representation `rendered`).

use std::time::Duration;

use futures::StreamExt;

/// Locates the Chrome binary: `SPIDERHEAD_CHROME` if set and non-empty, else the
/// first known install path that exists, else a `chromium`/`google-chrome` on `PATH`; `None` when neither is found.
pub fn chrome_executable() -> Option<std::path::PathBuf> {
    if let Ok(path) = std::env::var("SPIDERHEAD_CHROME") {
        if !path.is_empty() {
            return Some(std::path::PathBuf::from(path));
        }
    }
    #[cfg(target_os = "macos")]
    let candidates = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ];
    #[cfg(not(any(target_os = "macos", windows)))]
    let candidates = ["/usr/bin/google-chrome", "/usr/bin/chromium"];
    #[cfg(windows)]
    let candidates: Vec<std::path::PathBuf> = ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"]
        .iter()
        .filter_map(std::env::var_os)
        .flat_map(|root| {
            [
                "Google/Chrome/Application/chrome.exe",
                "Chromium/Application/chrome.exe",
                "Microsoft/Edge/Application/msedge.exe",
            ]
            .map(|program| std::path::Path::new(&root).join(program))
        })
        .collect();
    candidates
        .iter()
        .map(std::path::PathBuf::from)
        .find(|path| path.exists())
        .or_else(|| on_path(&["chromium", "google-chrome", "chrome"]))
}

/// First of `names` that resolves to a file in a `PATH` directory.
fn on_path(names: &[&str]) -> Option<std::path::PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .flat_map(|dir| {
            names
                .iter()
                .map(move |name| dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
        })
        .find(|path| path.is_file())
}

/// Pages one browser renders before a fresh one takes over; a long-lived browser keeps growing.
const PAGES_PER_BROWSER: usize = 500;

/// A running browser with a profile of its own, so any number of them work side by side.
struct Session {
    browser: chromiumoxide::Browser,
    driver: tokio::task::JoinHandle<()>,
    profile: std::path::PathBuf,
    opened: std::sync::atomic::AtomicUsize,
}

impl Session {
    async fn launch() -> Result<Self, String> {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let executable = chrome_executable()
            .ok_or_else(|| "no Chrome installation found (set SPIDERHEAD_CHROME)".to_string())?;
        let profile = std::env::temp_dir().join(format!(
            "spiderhead-browser-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let config = chromiumoxide::BrowserConfig::builder()
            .chrome_executable(executable)
            .user_data_dir(&profile)
            .build()
            .map_err(|e| format!("browser config failed: {e}"))?;
        match chromiumoxide::Browser::launch(config).await {
            Ok((browser, mut handler)) => Ok(Self {
                browser,
                driver: tokio::spawn(async move { while handler.next().await.is_some() {} }),
                profile,
                opened: std::sync::atomic::AtomicUsize::new(0),
            }),
            Err(error) => {
                let _ = std::fs::remove_dir_all(&profile);
                Err(format!("launch failed: {error}"))
            }
        }
    }

    /// The DOM of `url` in a tab of its own, once it has loaded or the time is up.
    async fn render(
        &self,
        url: &str,
        user_agent: &str,
        timeout: Duration,
    ) -> Result<String, String> {
        let page = self
            .browser
            .new_page("about:blank")
            .await
            .map_err(|e| format!("page failed: {e}"))?;
        let html = tokio::time::timeout(timeout + GRACE, async {
            page.set_user_agent(user_agent)
                .await
                .map_err(|e| format!("page failed: {e}"))?;
            // A page that never finishes loading still has a DOM worth reading.
            match tokio::time::timeout(timeout, page.goto(url)).await {
                Ok(Err(e)) => return Err(format!("page failed: {e}")),
                Ok(Ok(_)) | Err(_) => {}
            }
            page.content()
                .await
                .map_err(|e| format!("content failed: {e}"))
        })
        .await
        .unwrap_or_else(|_| Err("the browser did not answer in time".to_owned()));
        let _ = tokio::time::timeout(GRACE, page.close()).await;
        html
    }

    async fn close(mut self) {
        if tokio::time::timeout(GRACE, self.browser.close())
            .await
            .map_or(true, |closed| closed.is_err())
        {
            let _ = self.browser.kill().await;
        }
        let _ = tokio::time::timeout(GRACE, self.browser.wait()).await;
        self.driver.abort();
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

const GRACE: Duration = Duration::from_secs(5);

/// Renders pages in one shared browser: started on the first page, replaced when it
/// has crashed or grown old. Pages may be rendered side by side, each in its own tab.
#[derive(Default)]
pub struct Renderer {
    session: tokio::sync::RwLock<Option<Session>>,
}

impl Renderer {
    /// Loads `url` and returns the serialized DOM. Errors if no Chrome is found or the
    /// browser cannot launch or open the page.
    pub async fn render(
        &self,
        url: &str,
        user_agent: &str,
        timeout_seconds: f64,
    ) -> Result<String, String> {
        loop {
            {
                let session = self.session.read().await;
                if let Some(session) = session.as_ref().filter(|s| !s.spent()) {
                    session
                        .opened
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return session
                        .render(url, user_agent, Duration::from_secs_f64(timeout_seconds))
                        .await;
                }
            }
            // The write lock waits for open tabs, so no page loses its browser.
            let mut session = self.session.write().await;
            if session.as_ref().is_none_or(Session::spent) {
                if let Some(old) = session.take() {
                    old.close().await;
                }
                *session = Some(Session::launch().await?);
            }
        }
    }

    /// Ends the browser and removes its profile.
    pub async fn close(self) {
        if let Some(session) = self.session.into_inner() {
            session.close().await;
        }
    }
}

impl Session {
    fn spent(&self) -> bool {
        self.driver.is_finished()
            || self.opened.load(std::sync::atomic::Ordering::Relaxed) >= PAGES_PER_BROWSER
    }
}

/// [`Renderer::render`] for a single page.
pub async fn render_document(
    url: &str,
    user_agent: &str,
    timeout_seconds: f64,
) -> Result<String, String> {
    let renderer = Renderer::default();
    let html = renderer.render(url, user_agent, timeout_seconds).await;
    renderer.close().await;
    html
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_detection_reports_missing_gracefully() {
        // Without asserting presence, the call must not panic.
        let _ = chrome_executable();
    }
}
