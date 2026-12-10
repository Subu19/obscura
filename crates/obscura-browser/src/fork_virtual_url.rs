//! Fork-only: adopt a URL the page routed to itself.
//!
//! A single page app answers a click by calling `history.pushState` and
//! rendering the next view in place. `bootstrap.js` tracks that in
//! `__virtualUrl` so `location.href` reads correctly, but nothing on the Rust
//! side ever looked at it, so the page had moved on while `page.url()` still
//! reported the old document. To a CDP client that is a click that did nothing,
//! and `tools/ab/clicklocal.mjs` reports it as `spa route: FAILED`.
//!
//! Ported from fork commit `d7dca7a`. Kept out of `page.rs` so an upstream
//! rewrite of that file does not touch it; Rust allows an inherent impl in any
//! module of the defining crate, so the call site still reads
//! `self.sync_virtual_url()`.

use url::Url;
use obscura_js::runtime::HistoryUpdate;

use crate::page::Page;

/// HTML Living Standard "can have its URL rewritten":
/// https://html.spec.whatwg.org/multipage/nav-history-apis.html#can-have-its-url-rewritten
pub(crate) fn can_rewrite_document_url(current: &Url, target: &Url) -> bool {
    if current.scheme() != target.scheme()
        || current.username() != target.username()
        || current.password() != target.password()
        || current.host() != target.host()
        || current.port_or_known_default() != target.port_or_known_default()
    {
        return false;
    }
    match target.scheme() {
        "http" | "https" => true,
        "file" => current.path() == target.path(),
        _ => current.path() == target.path() && current.query() == target.query(),
    }
}

impl Page {
    /// Adopt a URL the page routed to itself, without fetching anything.
    ///
    /// Returns whether the URL changed.
    /// A target that equals the current URL apart from a present fragment is a
    /// same-document navigation (HTML "navigate to a fragment"), as in Chrome:
    /// no fetch and no new document. Hash-routed apps navigate this way, and a
    /// full reload per route cost about a second each.
    pub fn is_fragment_navigation(&self, url: &str) -> bool {
        if !self.has_js() || self.has_pending_navigation() { return false; }
        let (Ok(mut target), Ok(mut current)) = (url::Url::parse(url), url::Url::parse(&self.url_string())) else {
            return false;
        };
        if target.fragment().is_none() || !matches!(target.scheme(), "http" | "https") { return false; }
        target.set_fragment(None);
        current.set_fragment(None);
        target == current
    }

    /// Serve a fragment-only navigation inside the document. Returns false,
    /// leaving the caller to load the URL, when it is not one or the page did
    /// not end up at the target.
    pub fn navigate_to_fragment(&mut self, url: &str) -> bool {
        if !self.is_fragment_navigation(url) { return false; }
        let Ok(target) = url::Url::parse(url) else { return false };
        // The location setter applies the same rule and fires popstate/hashchange.
        // Page::evaluate takes one expression; statements would return null unrun.
        self.evaluate(&format!("(location.href = {}, true)", serde_json::Value::from(target.as_str())));
        if self.has_pending_navigation() { return false; }
        self.sync_virtual_url();
        url::Url::parse(&self.url_string()).is_ok_and(|current| current == target)
    }

    pub fn sync_virtual_url(&mut self) -> bool {
        let Some(js) = self.js.as_mut() else {
            return false;
        };
        let Ok(value) = js.take_history_update() else {
            return false;
        };
        self.adopt_virtual_url(value)
    }

    /// Flush history mutations before replacing a document, without adopting
    /// a Location setter's uncommitted navigation preview.
    pub fn sync_history_updates(&mut self) -> bool {
        let Some(js) = self.js.as_mut() else { return false; };
        let Ok(value) = js.take_history_update() else { return false; };
        if !matches!(&value, HistoryUpdate::Entries { .. }) { return false; }
        self.adopt_virtual_url(value)
    }

    fn adopt_virtual_url(&mut self, value: HistoryUpdate) -> bool {
        let virtual_url = match &value {
            HistoryUpdate::Url(url) | HistoryUpdate::Entries { url, .. } => url,
        };
        if virtual_url.is_empty() {
            return false;
        };
        let Ok(parsed) = Url::parse(virtual_url) else {
            return false;
        };
        let Some(current) = self.url.as_ref() else {
            return false;
        };
        // Enforce HTML "can have its URL rewritten" so opaque-origin documents
        // (data:, about:blank, file:) or cross-scheme URLs (blob: -> https:)
        // cannot escalate Page.url or ObscuraState.url into another origin.
        if !can_rewrite_document_url(current, &parsed) {
            return false;
        }
        let changed = current != &parsed;
        if matches!(&value, HistoryUpdate::Entries { .. }) {
            if !self.apply_history_update(value) {
                return false;
            }
            self.url = Some(parsed);
            let url = self.url_string();
            if let Some(js) = &self.js {
                js.set_url(&url);
            }
            self.sync_js_session_history();
        } else if changed {
            self.url = Some(parsed);
            let url = self.url_string();
            if let Some(js) = &self.js {
                js.set_url(&url);
            }
            self.push_same_document_history(url);
        }
        changed
    }
}
