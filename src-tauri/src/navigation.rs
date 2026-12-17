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
        Self::for_window_in(config, window, cfg!(dev))
    }

    /// [`Self::for_window`] with the build's dev-ness given: `cfg(dev)` is on in `cargo test`
    /// (no `custom-protocol` feature), so the release rule is only reachable through here.
    fn for_window_in(
        config: &tauri::Config,
        window: &tauri::utils::config::WindowConfig,
        dev: bool,
    ) -> Self {
        let dev = if dev { config.build.dev_url.as_ref() } else { None };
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

    /// [`Self::decide`] on a URL as text, for the tests: stricter than the parser (white space
    /// or a control character anywhere, which the parser would strip or drop, and text that
    /// does not parse are refused). Production never goes through it: the handler gets the
    /// `Url` Tauri already parsed.
    #[cfg(test)]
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
        crate::stderr::notice(&format!(
            "tablemax: refused a {} to a {}: URL",
            match seen.request {
                Request::Navigation => "navigation",
                Request::NewWindow => "new window",
            },
            seen.url.scheme()
        ));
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

    /// `for_window` takes the app origin of this system with the window's `useHttpsScheme`.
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

    /// The release rule, which `cfg(dev)` hides in `cargo test`: with `dev = false` the dev
    /// server's URL is refused whatever the config says, the app origin stays; with
    /// `dev = true` the dev server stays too.
    #[test]
    fn the_dev_url_stays_only_when_dev_is_on() {
        let mut config = tauri::Config::default();
        config.build.dev_url = Some(Url::parse("http://localhost:1420/").unwrap());
        let window = tauri::utils::config::WindowConfig::default();
        let app = if cfg!(windows) { "http://tauri.localhost/" } else { "tauri://localhost/" };
        let release = AppOrigins::for_window_in(&config, &window, false);
        assert_eq!(release.decide_str("http://localhost:1420/"), Decision::Refuse);
        assert_eq!(release.decide_str("http://localhost:1420/src/main.tsx"), Decision::Refuse);
        assert_eq!(release.decide_str(app), Decision::Stay);
        let dev = AppOrigins::for_window_in(&config, &window, true);
        assert_eq!(dev.decide_str("http://localhost:1420/"), Decision::Stay);
        assert_eq!(dev.decide_str(app), Decision::Stay);
        assert_eq!(dev.decide_str("http://localhost:1421/"), Decision::Refuse);
        // Without a `devUrl` in the config a dev build has nothing extra either.
        let none = AppOrigins::for_window_in(&tauri::Config::default(), &window, true);
        assert_eq!(none.decide_str("http://localhost:1420/"), Decision::Refuse);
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
    /// guards it: no other code outside the tests builds one, and nothing else lets Tauri
    /// build one (a window declared in a config file without `create: false`, a capability
    /// that lets a page create one).
    #[test]
    fn every_window_is_built_guarded() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));

        // The identifiers that build (or name the builder of) a window or a webview.
        const BUILDERS: [&str; 3] = ["WebviewWindowBuilder", "WindowBuilder", "WebviewBuilder"];
        const BUILDER_OWNERS: [&str; 3] = ["WebviewWindow", "Window", "Webview"];
        const BUILD_CALLS: [&str; 3] = ["add_child", "create_webview_window", "create_webview"];

        fn files(dir: &std::path::Path, ext: &str, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    files(&path, ext, out);
                } else if path.extension().is_some_and(|e| e == ext) {
                    out.push(path);
                }
            }
        }

        /// The identifiers of `text`, comment lines left out. With `skip_tests`, also the
        /// items under `#[cfg(test)]` (rustfmt layout: the item ends at the first line that
        /// is only the closing brace at the attribute's own indent).
        fn idents(text: &str, skip_tests: bool) -> Vec<String> {
            let mut kept = String::new();
            let mut lines = text.lines();
            while let Some(line) = lines.next() {
                let trimmed = line.trim_start();
                if trimmed.starts_with("//") {
                    continue;
                }
                if skip_tests && trimmed == "#[cfg(test)]" {
                    let indent = &line[..line.len() - trimmed.len()];
                    let close = format!("{indent}}}");
                    // The item: more attributes, then a head ending in `{` (skip to the
                    // closing brace) or in `;` (one statement, such as `mod tests;`).
                    for item in lines.by_ref() {
                        let head = item.trim_end();
                        if head.trim_start().starts_with("#[") {
                            continue;
                        }
                        if head.ends_with(';') {
                            break;
                        }
                        if head.ends_with('{') {
                            for body in lines.by_ref() {
                                if body.trim_end() == close {
                                    break;
                                }
                            }
                            break;
                        }
                    }
                    continue;
                }
                kept.push_str(line);
                kept.push('\n');
            }
            let mut out = Vec::new();
            let mut word = String::new();
            // `::` is kept as a token of its own, so `Window::builder(` reads as three.
            let mut chars = kept.chars().peekable();
            while let Some(c) = chars.next() {
                if c.is_alphanumeric() || c == '_' {
                    word.push(c);
                    continue;
                }
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
                if c == ':' && chars.peek() == Some(&':') {
                    chars.next();
                    out.push("::".to_string());
                }
            }
            if !word.is_empty() {
                out.push(word);
            }
            out
        }

        /// What `text` builds with, as `name x count` lines; also refuses a renaming `use`.
        fn found(text: &str, skip_tests: bool) -> Vec<String> {
            let tokens = idents(text, skip_tests);
            let mut out = Vec::new();
            for (i, token) in tokens.iter().enumerate() {
                let token = token.as_str();
                let next = tokens.get(i + 1).map(String::as_str);
                if BUILDERS.contains(&token) || BUILD_CALLS.contains(&token) {
                    out.push(token.to_string());
                }
                // `WebviewWindow::builder(`, `tauri::Window::builder(`, `Webview::builder(`.
                if BUILDER_OWNERS.contains(&token)
                    && next == Some("::")
                    && tokens.get(i + 2).map(String::as_str) == Some("builder")
                {
                    out.push(format!("{token}::builder"));
                }
                if BUILDERS.contains(&token) && next == Some("as") {
                    out.push(format!("{token} as"));
                }
            }
            out
        }

        // The scan reads the whole of every source file, test modules apart.
        let mut sources = Vec::new();
        files(&root.join("src"), "rs", &mut sources);
        assert!(sources.len() > 20, "{} source files found", sources.len());
        sources.sort();
        let mut seen = Vec::new();
        for file in &sources {
            let text = std::fs::read_to_string(file).unwrap();
            let name = file.strip_prefix(root.join("src")).unwrap().to_string_lossy().replace('\\', "/");
            for what in found(&text, true) {
                seen.push(format!("{name}: {what}"));
            }
            // An alias renames a builder for every scan above: refused anywhere, tests too.
            for what in found(&text, false) {
                assert!(!what.ends_with(" as"), "{name}: `use … {what} …`: no alias of a window builder");
            }
        }
        assert_eq!(
            seen,
            [
                // The one construction.
                "commands.rs: WebviewWindowBuilder",
                // `guard` takes and gives back the builder, it builds nothing.
                "navigation.rs: WebviewWindowBuilder",
                "navigation.rs: WebviewWindowBuilder",
            ],
            "a window is built in `commands::build_window_watched` only"
        );
        let commands = include_str!("commands.rs");
        let watched = &commands[commands.find("pub fn build_window_watched").unwrap()..];
        let watched = &watched[..watched.find("\n}\n").unwrap()];
        assert!(watched.contains("WebviewWindowBuilder::from_config(manager, &config)"), "{watched}");
        assert!(watched.contains("crate::navigation::guard(builder, origins, watch).build()"), "{watched}");

        // A window declared in a config file is built by Tauri itself, with no handler,
        // unless it says `create: false`.
        let mut configs = Vec::new();
        for entry in std::fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            if name.starts_with("tauri") && name.contains(".conf.") {
                configs.push(path);
            }
        }
        configs.sort();
        assert!(
            configs.iter().any(|p| p.ends_with("tauri.conf.json")),
            "tauri.conf.json not found in {configs:?}"
        );
        for path in &configs {
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            assert!(name.ends_with(".json"), "{name}: only JSON config files are checked here");
            let config: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            let windows = &config["app"]["windows"];
            if windows.is_null() {
                continue;
            }
            let windows = windows.as_array().unwrap_or_else(|| panic!("{name}: app.windows is not a list"));
            for (i, window) in windows.iter().enumerate() {
                assert_eq!(
                    window["create"],
                    serde_json::json!(false),
                    "{name}: app.windows[{i}] must say \"create\": false (the app builds it, guarded)"
                );
            }
        }

        // No capability lets a page create a window or a webview.
        let mut capabilities = Vec::new();
        files(&root.join("capabilities"), "json", &mut capabilities);
        assert!(!capabilities.is_empty(), "no capability file found");
        for path in &capabilities {
            let text = std::fs::read_to_string(path).unwrap().to_lowercase();
            for banned in ["create-webview", "create_webview", "allow-create"] {
                assert!(
                    !text.contains(banned),
                    "{}: a capability grants a window or webview creation (`{banned}`)",
                    path.file_name().unwrap().to_string_lossy()
                );
            }
        }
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
