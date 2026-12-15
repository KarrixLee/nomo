# Generates Nomo tray glyph SVGs (connected / disconnected):
#   mac-*.svg  macOS menu bar template (one colour; macOS tints it, so no shading)
#   win-*.svg  Windows tray, in colour with a glass finish like the app icon
import math, pathlib
OUT = pathlib.Path(__file__).parent
CX, CY = 868.5, 864.5
A0, A1 = math.radians(184), math.radians(266)
BLOB = 237
BANDS = [(297, 454), (464, 621), (631, 789)]   # inner->outer radii, 10-unit gaps
INSET = 12                                       # stroke-join rounding adds this back
VB = "70 70 954 954"   # right/bottom edge = app icon edge, so the blob is clipped like the icon
# Glass lets the background through, more on the inner bands: paler on a light
# taskbar, deeper on a dark one, like the app icon's light and dark renders.
BAND_ALPHA = [0.6, 0.76, 0.88]   # inner, middle, outer
RIM = 6                # glass edge highlight width

def pt(r, a): return CX + r*math.cos(a), CY + r*math.sin(a)

def band(r0, r1, inset=INSET):
    r0, r1 = r0 + inset, r1 - inset
    p = [pt(r1, A0), pt(r1, A1), pt(r0, A1), pt(r0, A0)]
    f = lambda q: f"{q[0]:.1f} {q[1]:.1f}"
    return (f"M{f(p[0])} A{r1} {r1} 0 0 1 {f(p[1])} L{f(p[2])} "
            f"A{r0} {r0} 0 0 0 {f(p[3])} Z")

EYES = [(734.8, 863.7), (845.8, 794.7)]
def eyes(open_, paint):
    if open_:  # the app icon's exact eyes
        w, h = 46, 100
        return "".join(f'<rect x="{x-w/2:.1f}" y="{y-h/2:.1f}" width="{w}" height="{h}" rx="23" '
                       f'fill="{paint}" transform="rotate(-23 {x} {y})"/>' for x, y in EYES)
    # Closed: a plain "- -" dash per eye, centred exactly where the open eye is, tilted with the face.
    return "".join(f'<rect x="-38" y="-15.5" width="76" height="31" rx="15.5" fill="{paint}" '
                   f'transform="translate({x} {y}) rotate(-23)"/>' for x, y in EYES)

Z_TILT = -12   # degrees; a little playful tilt, the same way the face leans

def zee(x, y, size):  # one Z as a thick stroked path, top-left at (x, y), tilted about its centre
    cx, cy, a = x + size / 2, y + size / 2, math.radians(Z_TILT)
    def r(px, py):
        dx, dy = px - cx, py - cy
        return f"{cx + dx*math.cos(a) - dy*math.sin(a):.1f} {cy + dx*math.sin(a) + dy*math.cos(a):.1f}"
    return f"M{r(x, y)} L{r(x + size, y)} L{r(x, y + size)} L{r(x + size, y + size)}"

# Sleeping: a small z near the blob, a bigger Z floating up-left where the arcs were.
ZEES = [(590, 500, 120), (270, 200, 210)]
Z_STROKE = 66
ZEE_D = " ".join(zee(*z) for z in ZEES)

DEFS = '''<radialGradient id="g" cx="0" cy="0" r="1" gradientUnits="userSpaceOnUse"
 gradientTransform="matrix(-605.5 -585.5 596.44 -597.635 945 951)">
<stop stop-color="#3941FF"/><stop offset=".245" stop-color="#7A9DFF"/>
<stop offset=".332" stop-color="#B1A7FF"/><stop offset="1" stop-color="#ED7C5A"/></radialGradient>
<linearGradient id="sheen" x1="0" y1="0" x2=".75" y2=".9">
<stop stop-color="#fff" stop-opacity=".3"/><stop offset=".5" stop-color="#fff" stop-opacity="0"/></linearGradient>
<linearGradient id="rim" x1="0" y1="0" x2="1" y2="1">
<stop stop-color="#fff" stop-opacity=".9"/><stop offset=".35" stop-color="#fff" stop-opacity=".05"/>
<stop offset=".7" stop-color="#fff" stop-opacity=".03"/><stop offset="1" stop-color="#fff" stop-opacity=".6"/></linearGradient>
<linearGradient id="milk" x1="0" y1="0" x2="0" y2="1">
<stop stop-color="#fff" stop-opacity=".06"/><stop offset="1" stop-color="#fff" stop-opacity="0"/></linearGradient>
<radialGradient id="blobsheen" cx=".3" cy=".26" r=".6">
<stop stop-color="#fff" stop-opacity=".14"/><stop offset="1" stop-color="#fff" stop-opacity="0"/></radialGradient>
<linearGradient id="eye" x1="0" y1="0" x2="0" y2="1"><stop stop-color="#21276B"/><stop offset="1" stop-color="#363E99"/></linearGradient>
<linearGradient id="eyeU" x1="0" y1="740" x2="0" y2="930" gradientUnits="userSpaceOnUse"><stop stop-color="#21276B"/><stop offset="1" stop-color="#363E99"/></linearGradient>
<filter id="grey"><feColorMatrix type="saturate" values="0"/></filter>
<filter id="shadow" x="-10%" y="-10%" width="130%" height="130%">
<feGaussianBlur in="SourceAlpha" stdDeviation="14"/><feOffset dy="12"/>
<feComponentTransfer><feFuncA type="linear" slope=".28"/></feComponentTransfer>
<feMerge><feMergeNode/><feMergeNode in="SourceGraphic"/></feMerge></filter>
<clipPath id="edge"><rect x="0" y="0" width="1024" height="1024" rx="230"/></clipPath>'''

def band_bbox(r0, r1):
    pts = [pt(r, A0 + (A1 - A0) * i / 40) for r in (r0, r1) for i in range(41)]
    xs, ys = [q[0] for q in pts], [q[1] for q in pts]
    return min(xs), min(ys), max(xs) - min(xs), max(ys) - min(ys)

def glass_bands():
    # Overlays (milk, sheen) are painted through a mask of the band, so the
    # translucent fill and its rounding stroke never overlap and double up.
    out, masks = [], []
    for i, b in enumerate(BANDS):
        d, rim = band(*b), band(*b, inset=RIM / 2)
        x, y, w, h = band_bbox(*b)
        masks.append(f'<mask id="b{i}" maskUnits="userSpaceOnUse" x="0" y="0" width="1200" height="1200">'
                     f'<path d="{d}" fill="#fff" stroke="#fff" stroke-width="{2*INSET}" stroke-linejoin="round"/></mask>')
        box = f'x="{x:.0f}" y="{y:.0f}" width="{w:.0f}" height="{h:.0f}"'
        out.append(f'<g opacity="{BAND_ALPHA[i]}">'
                   f'<path d="{d}" fill="url(#g)" stroke="url(#g)" stroke-width="{2*INSET}" stroke-linejoin="round"/>'
                   f'<g mask="url(#b{i})"><rect {box} fill="url(#milk)"/><rect {box} fill="url(#sheen)"/></g>'
                   f'<path d="{rim}" fill="none" stroke="url(#rim)" stroke-width="{RIM}" stroke-linejoin="round"/></g>')
    return "<defs>" + "".join(masks) + "</defs>" + "".join(out)

def glass_zees():
    s = f'stroke-width="{Z_STROKE}" stroke-linejoin="round" stroke-linecap="round" fill="none"'
    return (f'<path d="{ZEE_D}" stroke="url(#g)" {s}/>'
            f'<path d="{ZEE_D}" stroke="#fff" stroke-opacity=".22" {s}/>')

def glass_blob(connected):
    return (f'<circle cx="{CX}" cy="{CY}" r="{BLOB}" fill="url(#g)"/>'
            f'<circle cx="{CX}" cy="{CY}" r="{BLOB}" fill="url(#blobsheen)"/>'
            f'<circle cx="{CX}" cy="{CY}" r="{BLOB - RIM/2}" fill="none" stroke="url(#rim)" stroke-width="{RIM}"/>' +
            eyes(connected, "url(#eyeU)"))

def win(connected):
    body = (glass_bands() if connected else glass_zees()) + glass_blob(connected)
    grey = '' if connected else ' filter="url(#grey)" opacity=".85"'
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{VB}"><defs>{DEFS}</defs>'
            f'<g clip-path="url(#edge)"><g{grey}><g filter="url(#shadow)">{body}</g></g></g></svg>')

def mac(connected):
    mask = (f'<mask id="m" maskUnits="userSpaceOnUse" x="0" y="0" width="1200" height="1200">'
            f'<rect width="1200" height="1200" fill="#fff"/>{eyes(connected, "#000")}</mask>')
    if connected:
        shapes = (f'<g stroke="#000" stroke-width="{2*INSET}" stroke-linejoin="round">'
                  + "".join(f'<path d="{band(*b)}"/>' for b in BANDS) + '</g>')
    else:
        shapes = (f'<path d="{ZEE_D}" fill="none" stroke="#000" stroke-width="{Z_STROKE}" '
                  f'stroke-linejoin="round" stroke-linecap="round"/>')
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{VB}"><defs>{mask}'
            f'<clipPath id="edge"><rect x="0" y="0" width="1024" height="1024" rx="230"/></clipPath></defs>'
            f'<g clip-path="url(#edge)">{shapes}'
            f'<circle cx="{CX}" cy="{CY}" r="{BLOB}" fill="#000" mask="url(#m)"/></g></svg>')

# Windows tray .ico (NOM-339): one PNG frame per size, so Windows picks the exact one for 100% to 400% scaling
# (16 = 100%, 20 = 125%, 24 = 150%, 32 = 200%, 40 = 250%, 48 = 300%, 64 = 400%). Frames rendered by rsvg-convert,
# the renderer of the approved 9 Dec files (these match them pixel for pixel), packed with the stdlib.
ICO_SIZES = [16, 20, 24, 32, 40, 48, 64]

def ico(svg):
    import struct, subprocess
    frames = [subprocess.run(["rsvg-convert", "-w", str(n), "-h", str(n), str(svg)],
                             check=True, capture_output=True).stdout for n in ICO_SIZES]
    out, offset = [struct.pack("<HHH", 0, 1, len(frames))], 6 + 16 * len(frames)
    for n, png in zip(ICO_SIZES, frames):
        out.append(struct.pack("<BBBBHHII", n, n, 0, 0, 1, 32, len(png), offset))
        offset += len(png)
    return b"".join(out + frames)

for c in (True, False):
    s = "connected" if c else "disconnected"
    (OUT/f"mac-{s}.svg").write_text(mac(c))
    (OUT/f"win-{s}.svg").write_text(win(c))
    (OUT/f"tray-{s}.ico").write_bytes(ico(OUT/f"win-{s}.svg"))
print("ok")
