//! The pairing QR: a byte-mode encoder for versions 1..10 at EC levels L and Q, matrices byte-identical to
//! qrcode@1.5.4, and the standalone SVG the pairing page embeds (`qr/qr.ts`, `qr/qr-svg.ts`).
//! M9: being ported (stub API below; the body lands with the encoder).

/// Error-correction level (`ECLevel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EcLevel {
    L,
    Q,
}

/// `renderQRSVG(text, { ecLevel })`, quiet zone 4, 512 px. Q falls back to L when Q overflows v10.
/// `None` when the payload is too large even at L (TypeScript throws).
pub fn render_qr_svg(_text: &str, _level: EcLevel) -> Option<String> {
    None
}
