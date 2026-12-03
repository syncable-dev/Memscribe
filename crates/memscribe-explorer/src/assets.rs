//! The web app, compiled into the binary so the explorer needs no files beside
//! it and no network.

/// A static file the explorer serves.
#[derive(Clone, Copy, Debug)]
pub struct Asset {
    /// Its `Content-Type`.
    pub content_type: &'static str,
    /// Its contents.
    pub body: &'static str,
}

const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const SVG: &str = "image/svg+xml";

/// Every served path with its type and contents.
const ASSETS: &[(&str, &str, &str)] = &[
    ("/", HTML, include_str!("../web/index.html")),
    ("/app.css", CSS, include_str!("../web/app.css")),
    ("/logo.svg", SVG, include_str!("../web/logo.svg")),
    ("/js/app.js", JS, include_str!("../web/js/app.js")),
    ("/js/api.js", JS, include_str!("../web/js/api.js")),
    (
        "/js/components.js",
        JS,
        include_str!("../web/js/components.js"),
    ),
    ("/js/drawer.js", JS, include_str!("../web/js/drawer.js")),
    ("/js/format.js", JS, include_str!("../web/js/format.js")),
    ("/js/html.js", JS, include_str!("../web/js/html.js")),
    ("/js/icons.js", JS, include_str!("../web/js/icons.js")),
    ("/js/palette.js", JS, include_str!("../web/js/palette.js")),
    ("/js/router.js", JS, include_str!("../web/js/router.js")),
    (
        "/js/views/overview.js",
        JS,
        include_str!("../web/js/views/overview.js"),
    ),
    (
        "/js/views/decisions.js",
        JS,
        include_str!("../web/js/views/decisions.js"),
    ),
    (
        "/js/views/conversations.js",
        JS,
        include_str!("../web/js/views/conversations.js"),
    ),
    (
        "/js/views/edits.js",
        JS,
        include_str!("../web/js/views/edits.js"),
    ),
    (
        "/js/views/sessions.js",
        JS,
        include_str!("../web/js/views/sessions.js"),
    ),
];

/// The asset served at `path`.
#[must_use]
pub fn find(path: &str) -> Option<Asset> {
    let path = if path == "/index.html" { "/" } else { path };
    ASSETS
        .iter()
        .find(|(served_at, _, _)| *served_at == path)
        .map(|&(_, content_type, body)| Asset { content_type, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The quoted value after each `marker` in `text`.
    fn quoted_after<'a>(text: &'a str, marker: &str) -> Vec<&'a str> {
        text.split(marker)
            .skip(1)
            .filter_map(|rest| rest.split(['"', '\'']).next())
            .collect()
    }

    /// Resolve a relative module specifier against the importing file's path.
    fn resolve(importer: &str, specifier: &str) -> String {
        let mut parts: Vec<&str> = importer.split('/').collect();
        parts.pop();
        for piece in specifier.split('/') {
            match piece {
                "." => {}
                ".." => {
                    parts.pop();
                }
                name => parts.push(name),
            }
        }
        parts.join("/")
    }

    #[test]
    fn every_file_the_page_links_is_served() {
        let page = find("/").unwrap().body;
        let linked: Vec<&str> = quoted_after(page, "src=\"")
            .into_iter()
            .chain(quoted_after(page, "href=\""))
            .filter(|link| link.starts_with('/'))
            .collect();

        assert!(!linked.is_empty());
        for link in linked {
            assert!(
                find(link).is_some(),
                "index.html links {link}, which is not served"
            );
        }
    }

    #[test]
    fn every_module_a_script_imports_is_served() {
        for (path, content_type, body) in ASSETS {
            if *content_type != JS {
                continue;
            }
            for specifier in quoted_after(body, " from '") {
                let target = resolve(path, specifier);
                assert!(
                    find(&target).is_some(),
                    "{path} imports {target}, which is not served"
                );
            }
        }
    }

    #[test]
    fn index_html_is_also_served_by_name() {
        assert_eq!(find("/index.html").unwrap().content_type, HTML);
        assert!(find("/nope.js").is_none());
    }
}
