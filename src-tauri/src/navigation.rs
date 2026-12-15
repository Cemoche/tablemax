//! Where a window's webview may navigate (#748). A webview that navigates away from the app
//! replaces the app's page (and, through `on_page_load`, closes the window's sessions): an
//! `<a href>`, `location.href`, a `mailto:` link, a URL dropped on the window. So every window
//! is built with a navigation handler (`commands::build_window` → [`guard`]) that lets a
//! navigation happen only inside the app's own origin, and refuses every new-window request.
//!
//! The decision ([`AppOrigins::decide`]) is a pure function of the URL:
//!
//! - **Stay**: the app's own origin, as Tauri serves it on this system (`tauri://localhost` on
//!   Linux and macOS, `http://tauri.localhost` — `https://` with the window's
//!   `useHttpsScheme` — on Windows), and the `devUrl` of `tauri.conf.json` only in a dev build
//!   (`cfg(dev)`, set by `tauri-build`). Scheme, host and port compared exactly, after the URL
//!   parser's normalisation (case of a special scheme's host, default port, IDNA to punycode,
//!   backslashes of a special scheme); no user name or password.
//! - **Refuse**: everything else, `http(s)` and `mailto:` included. The app has no way to hand
//!   a URL to the system browser (no opener plugin, `capabilities` stay `core:default`), so an
//!   outside link is not opened anywhere; adding one is its own change.
//!
//! What the hook covers, per engine (wry 0.57, read in its sources):
//!
//! - WebKitGTK: `decide-policy` of type navigation action, main frame and sub-frames, the first
//!   load (seen as `tauri://localhost`, no `about:blank` before it) and fragment changes
//!   included (`tests/navigation_real_runtime.rs`); `target=_blank` and `window.open` are
//!   new-window actions, which end in `create`, answered by [`guard`]'s new-window handler
//!   (refused); a script's pop-up without a user gesture is blocked by WebKit before that.
//! - WKWebView: `decidePolicyForNavigationAction` (every frame); new windows through
//!   `createWebViewWithConfiguration` (refused).
//! - WebView2: `NavigationStarting` (main frame only: sub-frames have their own event, not
//!   hooked); new windows through `NewWindowRequested` (refused).
//!
//! Not covered: a URL Tauri cannot parse reaches no handler (tauri-runtime-wry lets it
//! navigate). Dropped files and URI lists are taken by Tauri's drag-drop handler before the
//! engine sees them (`dragDropEnabled`, on by default); a drop that still reaches the engine
//! is a navigation and goes through the same decision.

use std::sync::Arc;

use tauri::Url;
use tauri::webview::NewWindowResponse;

/// What the handler does with a navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The app's own page: the navigation happens.
    Stay,
    /// Anything else: cancelled, nothing is opened.
    Refuse,
}

/// Which request the webview made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// The page itself would change (link, `location`, form, drop, redirect, first load).
    Navigation,
    /// A new window was asked for (`window.open`, `target=_blank`): always refused.
    NewWindow,
}

/// One decision, as told to the watcher of [`guard`].
#[derive(Debug, Clone, Copy)]
pub struct Seen<'a> {
    pub request: Request,
    pub url: &'a Url,
    pub decision: Decision,
}

/// Told every decision of a guarded window (production: [`log_refusal`]).
pub type Watcher = Arc<dyn Fn(Seen<'_>) + Send + Sync>;

/// Scheme, host and port of an origin, as the URL parser normalises them.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Origin {
    scheme: String,
    host: String,
    port: Option<u16>,
}

impl Origin {
    /// The origin of `url`, or `None` when it has none to compare (no host, an opaque path
    /// such as `mailto:` / `data:` / `about:`, a user name or password).
    fn of(url: &Url) -> Option<Self> {
        if url.cannot_be_a_base() || !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        Some(Self {
            scheme: url.scheme().to_string(),
            host: url.host_str()?.to_string(),
            port: url.port_or_known_default(),
        })
    }
}

/// The origins a window's page may navigate within.
#[derive(Debug, Clone)]
pub struct AppOrigins {
    app: Origin,
    dev: Option<Origin>,
}

impl AppOrigins {
    /// `windows_like`: the system serves the app through `http(s)://tauri.localhost` (Windows,
    /// Android) rather than `tauri://localhost`; `https`: the window's `useHttpsScheme`;
    /// `dev`: the dev server's URL, given only in a dev build.
    pub fn new(windows_like: bool, https: bool, dev: Option<&Url>) -> Self {
        let app = if windows_like {
            Origin {
                scheme: if https { "https" } else { "http" }.to_string(),
                host: "tauri.localhost".to_string(),
                port: Some(if https { 443 } else { 80 }),
            }
        } else {
            Origin {
                scheme: "tauri".to_string(),
                host: "localhost".to_string(),
                port: None,
            }
        };
        Self {
            app,
            dev: dev.and_then(Origin::of),
        }
    }

    /// The origins of a window built from `window` in an app configured by `config`, on this
    /// system and in this build (the dev server only when `cfg(dev)`).
    pub fn for_window(config: &tauri::Config, window: &tauri::utils::config::WindowConfig) -> Self {
        let dev = if cfg!(dev) { config.build.dev_url.as_ref() } else { None };
        Self::new(
            cfg!(windows) || cfg!(target_os = "android"),
            window.use_https_scheme,
            dev,
        )
    }

    /// Whether a navigation of the page to `url` may happen.
    pub fn decide(&self, url: &Url) -> Decision {
        match Origin::of(url) {
            Some(origin) if origin == self.app || self.dev.as_ref() == Some(&origin) => Decision::Stay,
            _ => Decision::Refuse,
        }
    }

    /// [`Self::decide`] on a URL as text. Stricter than the parser: text with white space or a
    /// control character anywhere (which the parser would strip or drop) and text that does
    /// not parse are refused. The engines hand the handler a URL Tauri already parsed.
    pub fn decide_str(&self, url: &str) -> Decision {
        if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Decision::Refuse;
        }
        match Url::parse(url) {
            Ok(url) => self.decide(&url),
            Err(_) => Decision::Refuse,
        }
    }
}

/// `builder` with the navigation handler of `origins` and a new-window handler that refuses
/// every request; `watch` is told each decision.
pub fn guard<'a, R: tauri::Runtime, M: tauri::Manager<R>>(
    builder: tauri::WebviewWindowBuilder<'a, R, M>,
    origins: AppOrigins,
    watch: Watcher,
) -> tauri::WebviewWindowBuilder<'a, R, M> {
    let on_new_window = watch.clone();
    builder
        .on_navigation(move |url| {
            let decision = origins.decide(url);
            watch(Seen {
                request: Request::Navigation,
                url,
                decision,
            });
            decision == Decision::Stay
        })
        .on_new_window(move |url, _features| {
            on_new_window(Seen {
                request: Request::NewWindow,
                url: &url,
                decision: Decision::Refuse,
            });
            NewWindowResponse::Deny
        })
}

/// The production watcher: a refusal is written to stderr with the URL's scheme only (the
/// rest of a URL may carry anything).
pub fn log_refusal(seen: Seen<'_>) {
    if seen.decision == Decision::Refuse {
        eprintln!(
            "tablemax: refused a {} to a {}: URL",
            match seen.request {
                Request::Navigation => "navigation",
                Request::NewWindow => "new window",
            },
            seen.url.scheme()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linux() -> AppOrigins {
        AppOrigins::new(false, false, None)
    }

    fn windows(https: bool) -> AppOrigins {
        AppOrigins::new(true, https, None)
    }

    fn dev_url() -> Url {
        Url::parse("http://localhost:1420").unwrap()
    }

    fn assert_all(origins: &AppOrigins, urls: &[&str], want: Decision) {
        for url in urls {
            assert_eq!(origins.decide_str(url), want, "{url}");
        }
    }

    /// The app's own origin, with any path, query and fragment, on each system.
    #[test]
    fn the_app_origin_stays_with_any_path_query_or_fragment() {
        let paths = ["", "/", "/index.html", "/index.html?tab=2", "/#/workspace", "/a/b?c=d#e"];
        for path in paths {
            assert_eq!(linux().decide_str(&format!("tauri://localhost{path}")), Decision::Stay, "{path}");
            assert_eq!(windows(false).decide_str(&format!("http://tauri.localhost{path}")), Decision::Stay);
            assert_eq!(windows(true).decide_str(&format!("https://tauri.localhost{path}")), Decision::Stay);
        }
        // The default port is the origin itself; a special scheme's host is case-insensitive.
        assert_all(
            &windows(false),
            &["http://tauri.localhost:80/", "HTTP://TAURI.LOCALHOST/index.html", "http:\\\\tauri.localhost\\index.html"],
            Decision::Stay,
        );
        assert_eq!(windows(true).decide_str("https://tauri.localhost:443/"), Decision::Stay);
    }

    /// Each system has one app origin: the others are refused (on Linux, `tauri.localhost` is
    /// a loopback host name any local program could serve).
    #[test]
    fn only_this_systems_app_origin_stays() {
        assert_all(
            &linux(),
            &["http://tauri.localhost/", "https://tauri.localhost/", "http://localhost/"],
            Decision::Refuse,
        );
        assert_all(&windows(false), &["tauri://localhost/", "https://tauri.localhost/"], Decision::Refuse);
        assert_all(&windows(true), &["tauri://localhost/", "http://tauri.localhost/"], Decision::Refuse);
    }

    /// The dev server stays only when it is given, which `for_window` does in a dev build only.
    #[test]
    fn the_dev_server_stays_only_in_a_dev_build() {
        let dev = AppOrigins::new(false, false, Some(&dev_url()));
        assert_all(
            &dev,
            &["http://localhost:1420", "http://localhost:1420/src/main.tsx?t=1#x", "tauri://localhost/"],
            Decision::Stay,
        );
        assert_all(
            &dev,
            &[
                "http://localhost:1421/",
                "https://localhost:1420/",
                "http://127.0.0.1:1420/",
                "http://[::1]:1420/",
                "http://localhost/",
                "ws://localhost:1420/",
            ],
            Decision::Refuse,
        );
        assert_eq!(linux().decide_str("http://localhost:1420/"), Decision::Refuse);
    }

    /// `for_window` takes the dev URL from the config in a dev build only, and the app origin
    /// of this system with the window's `useHttpsScheme`.
    #[test]
    fn for_window_reads_the_config() {
        let mut config = tauri::Config::default();
        config.build.dev_url = Some(dev_url());
        let window = tauri::utils::config::WindowConfig::default();
        let origins = AppOrigins::for_window(&config, &window);
        assert_eq!(origins.decide(&dev_url()), if cfg!(dev) { Decision::Stay } else { Decision::Refuse });
        let app = if cfg!(windows) { "http://tauri.localhost/" } else { "tauri://localhost/" };
        assert_eq!(origins.decide_str(app), Decision::Stay);
    }

    /// Hosts, ports and user names that look like the app's origin are refused.
    #[test]
    fn look_alikes_are_refused() {
        let linux_like = [
            "tauri://localhost.evil.example/",
            "tauri://localhost./",
            "tauri://localhost:8080/",
            "tauri://LOCALHOST/",
            "tauri://user@localhost/",
            "tauri://user:pw@localhost/",
            "tauri:localhost",
            "tauri:/localhost/",
            "tauri:\\\\localhost\\",
            "tauri://evil.example/tauri://localhost",
            "http://evil.example/tauri://localhost",
            "evil.example/tauri://localhost",
            "tauri://[::1]/",
        ];
        assert_all(&linux(), &linux_like, Decision::Refuse);
        let dev = AppOrigins::new(false, false, Some(&dev_url()));
        assert_all(
            &dev,
            &[
                "http://localhost:1420@evil.example/",
                "http://localhost:1420.evil.example/",
                "http://user@localhost:1420/",
                "http://localhost.:1420/",
            ],
            Decision::Refuse,
        );
        assert_all(
            &windows(false),
            &[
                "http://tauri.localhost.evil.example/",
                "http://tauri.localhost./",
                "http://tauri.localhost:8080/",
                "http://tauri.localhost:443/",
                "http://evil.example\\@tauri.localhost/",
                "http://tauri.localhost@evil.example/",
                "http://user@tauri.localhost/",
                // Cyrillic "о": IDNA makes it punycode, another host.
                "http://tauri.lоcalhost/",
                "http://xn--tauri-localhost/",
                "http://[::1]/",
                "http://127.0.0.1/",
            ],
            Decision::Refuse,
        );
    }

    /// White space and control characters, which the parser strips or drops, and text that
    /// does not parse are refused.
    #[test]
    fn odd_or_unparsable_text_is_refused() {
        assert_all(
            &linux(),
            &[
                "",
                " ",
                " tauri://localhost/",
                "tauri://localhost/ ",
                "\ttauri://localhost/",
                "\u{0}tauri://localhost/",
                "tau\nri://localhost/",
                "tauri://local\thost/",
                "tauri://localhost/\u{7f}",
                "tauri://localhost/\u{a0}",
                "://localhost/",
                "localhost",
                "/index.html",
                "http://[::1/",
                "http://tauri.localhost:99999/",
            ],
            Decision::Refuse,
        );
    }

    /// Every window and webview of the app is built in `commands::build_window_watched`, which
    /// guards it: no other code outside the tests builds one.
    #[test]
    fn every_window_is_built_guarded() {
        fn sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    sources(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        sources(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
        let mut builders = Vec::new();
        for file in &files {
            let text = std::fs::read_to_string(file).unwrap();
            // The file without its `tests` module (whatever its visibility).
            let code: String = text
                .split("\n#[cfg(test)]\n")
                .enumerate()
                .filter(|(i, part)| *i == 0 || !part.lines().next().unwrap_or("").contains("mod tests"))
                .map(|(_, part)| part)
                .collect();
            let code = code.as_str();
            for pattern in ["WebviewWindowBuilder::", "WebviewBuilder::", "WindowBuilder::", ".add_child("] {
                for _ in code.matches(pattern) {
                    let name = file.file_name().unwrap().to_string_lossy().to_string();
                    builders.push(format!("{name}: {pattern}"));
                }
            }
        }
        builders.retain(|b| !b.starts_with("navigation.rs"));
        assert_eq!(builders, ["commands.rs: WebviewWindowBuilder::", "commands.rs: WindowBuilder::"]);
        let commands = include_str!("commands.rs");
        let watched = &commands[commands.find("pub fn build_window_watched").unwrap()..];
        let watched = &watched[..watched.find("\n}\n").unwrap()];
        assert!(watched.contains("crate::navigation::guard(builder, origins, watch).build()"), "{watched}");
    }

    /// Every other scheme is refused, the outside ones included (nothing opens them).
    #[test]
    fn other_schemes_are_refused() {
        let urls = [
            "https://example.invalid/",
            "http://example.invalid/",
            "mailto:x@example.invalid",
            "file:///etc/passwd",
            "file://localhost/index.html",
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,<p>x</p>",
            "blob:tauri://localhost/0b7c1c0e",
            "blob:http://tauri.localhost/0b7c1c0e",
            "about:blank",
            "about:srcdoc",
            "ftp://example.invalid/",
            "ws://tauri.localhost/",
            "ipc://localhost/",
            "asset://localhost/",
            "tablemax://localhost/",
            "view-source:tauri://localhost/",
            "x-custom:anything",
        ];
        for origins in [linux(), windows(false), windows(true)] {
            assert_all(&origins, &urls, Decision::Refuse);
        }
    }
}
