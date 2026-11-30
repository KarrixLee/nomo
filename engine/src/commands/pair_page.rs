//! The local pairing page `pair.html`: QR, click-to-reveal code, countdown and live status poll
//! (`core/pair-page.ts`, `core/icon-data.ts`). M9: being ported (stub API below).

/// The page's live-status poll parameters (`PairPageOptions.poll`).
#[derive(Debug, Clone, Copy)]
pub struct PagePoll<'a> {
    /// The worker base URL, no trailing slash.
    pub worker_url: &'a str,
    pub pairing_id: &'a str,
    pub pc_secret: &'a str,
}

/// `PairPageOptions`.
#[derive(Debug, Clone, Copy)]
pub struct PairPage<'a> {
    /// The QR as a complete `<svg …>…</svg>` string.
    pub svg: &'a str,
    /// The one-time code, or `None` (QR-only: the code section is hidden).
    pub code: Option<&'a str>,
    /// Epoch ms the pairing expires.
    pub expires_at: i64,
    pub poll: Option<PagePoll<'a>>,
}

/// `renderPairPage(opts)`.
pub fn render_pair_page(_page: &PairPage<'_>) -> String {
    String::new()
}
