#!/usr/bin/env python3
"""Build State's logo: a white S on a black rounded square, and every icon made from it.

    python3 tools/logo.py            # writes web/brand/

The S is drawn here, not taken from a font. Its centerline runs through the letter's extremes
(the top, the left of the upper bowl, the spine, the right of the lower bowl, the bottom) with
tangents that are horizontal or vertical there, and ends at the two terminals. A pen whose width
depends on the stroke (horizontals thinnest, the spine thickest) is offset along it exactly, and
each piece of the outline is refitted as one cubic curve. The upper bowl is a little narrower
than the lower one, as in type. The result is one closed filled path, with no strokes or text,
so it looks the same everywhere.

PNGs are rendered by headless Chrome (CHROME, default google-chrome) at 1024 px and scaled down;
favicon.ico packs 16, 32 and 48 px. Needs Pillow.
"""
import json, math, os, pathlib, subprocess, sys, tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "web" / "brand"

BOX = 512          # the logo's square, in its own units
RADIUS = 115       # corner radius, 22.5% of the side
INK = "#111111"    # the square
PAPER = "#ffffff"  # the S

S = dict(
    W=230, H=296,                 # the letter's box, centred in the square
    th=50, tv=56, ts=58,          # stroke: horizontals, verticals, spine
    tw=50, bw=50,                 # stroke at the top and bottom terminals
    k=0.65, ks=0.8,               # handle reach toward the tangents' crossing; at the spine
    spine=18,                     # the spine's angle below horizontal at its middle, degrees
    ly=0.25, ly2=0.25,            # height of the upper bowl's left and the lower bowl's right extremes
    lin=5, topin=5,               # the upper bowl drawn in by this much on both sides
    tx=0.52, bx=0.5,              # where the top and bottom extremes sit across the letter
    sy=2,                         # the spine's middle, below the letter's centre
    tt=0.24, ta=34,               # top terminal: height, and its stroke's lean from vertical
    bt=0.22, ba=32,               # bottom terminal: the same
)

# ------------------------------------------------------------------ geometry

def bez(c, t):
    u = 1 - t
    return tuple(u*u*u*c[0][i] + 3*u*u*t*c[1][i] + 3*u*t*t*c[2][i] + t*t*t*c[3][i] for i in (0, 1))

def dbez(c, t):
    u = 1 - t
    return tuple(3*u*u*(c[1][i]-c[0][i]) + 6*u*t*(c[2][i]-c[1][i]) + 3*t*t*(c[3][i]-c[2][i]) for i in (0, 1))

def unit(v):
    l = math.hypot(*v)
    return (v[0]/l, v[1]/l)

def skeleton(p):
    """The centerline: cubic segments with their pen widths at both ends."""
    W, H, th, tv, ts = p["W"], p["H"], p["th"], p["tv"], p["ts"]
    def lean(deg):  # a terminal's direction of travel: deg from straight up, toward the left
        r = math.radians(deg)
        return (-math.sin(r), -math.cos(r))
    a = math.radians(p["spine"])
    nodes = [
        ((W - p["tw"]/2*math.cos(math.radians(p["ta"])) - p["topin"], p["tt"]*H), lean(p["ta"]), p["tw"]),
        ((W*p["tx"], th/2), (-1, 0), th),
        ((tv/2 + p["lin"], H*p["ly"]), (0, 1), tv),
        ((W/2, H/2 + p["sy"]), (math.cos(a), math.sin(a)), ts),
        ((W - tv/2, H*(1 - p["ly2"])), (0, 1), tv),
        ((W*(1 - p["bx"]), H - th/2), (-1, 0), th),
        ((p["bw"]/2*math.cos(math.radians(p["ba"])), (1 - p["bt"])*H), lean(p["ba"]), p["bw"]),
    ]
    segs = []
    for i, ((P, T, w0), (Q, U, w3)) in enumerate(zip(nodes, nodes[1:])):
        # each handle reaches part of the way to where the two tangent lines cross,
        # so a segment stays inside that triangle and never wobbles
        den = T[0]*U[1] - T[1]*U[0]
        s = ((Q[0]-P[0])*U[1] - (Q[1]-P[1])*U[0]) / den
        t = -((Q[0]-P[0])*T[1] - (Q[1]-P[1])*T[0]) / den
        h0 = (p["ks"] if i == 3 else p["k"]) * s
        h3 = (p["ks"] if i == 2 else p["k"]) * t
        segs.append(([P, (P[0]+T[0]*h0, P[1]+T[1]*h0), (Q[0]-U[0]*h3, Q[1]-U[1]*h3), Q], w0, w3))
    return segs

def offset(c, w0, w3, side, n=200):
    """Points of one side of the stroke: the centerline moved along its normal by half the pen."""
    pts = []
    for i in range(n + 1):
        t = i / n
        q, d = bez(c, t), unit(dbez(c, t))
        e = t*t*(3 - 2*t)
        h = (w0 + (w3 - w0)*e) / 2 * side
        pts.append((q[0] + d[1]*h, q[1] - d[0]*h))
    return pts

def fit(pts):
    """One cubic through the ends of pts with the ends' tangents; least squares on the handles."""
    P0, P3 = pts[0], pts[-1]
    T0 = unit((pts[2][0]-P0[0], pts[2][1]-P0[1]))
    T3 = unit((pts[-3][0]-P3[0], pts[-3][1]-P3[1]))
    L = [0.0]
    for a, b in zip(pts, pts[1:]):
        L.append(L[-1] + math.hypot(b[0]-a[0], b[1]-a[1]))
    ts = [l / L[-1] for l in L]
    for _ in range(8):
        c00 = c01 = c11 = x0 = x1 = 0.0
        for q, t in zip(pts, ts):
            u = 1 - t
            a1 = (T0[0]*3*u*u*t, T0[1]*3*u*u*t)
            a2 = (T3[0]*3*u*t*t, T3[1]*3*u*t*t)
            b0, b1 = u*u*u + 3*u*u*t, 3*u*t*t + t*t*t
            r = (q[0] - P0[0]*b0 - P3[0]*b1, q[1] - P0[1]*b0 - P3[1]*b1)
            c00 += a1[0]*a1[0] + a1[1]*a1[1]; c01 += a1[0]*a2[0] + a1[1]*a2[1]; c11 += a2[0]*a2[0] + a2[1]*a2[1]
            x0 += a1[0]*r[0] + a1[1]*r[1]; x1 += a2[0]*r[0] + a2[1]*r[1]
        det = c00*c11 - c01*c01
        ha, hb = (x0*c11 - x1*c01) / det, (c00*x1 - c01*x0) / det
        c = [P0, (P0[0]+T0[0]*ha, P0[1]+T0[1]*ha), (P3[0]+T3[0]*hb, P3[1]+T3[1]*hb), P3]
        nts = []
        for q, t in zip(pts, ts):  # move each sample's parameter to its closest point
            b, d = bez(c, t), dbez(c, t)
            dd = d[0]*d[0] + d[1]*d[1]
            nts.append(min(1.0, max(0.0, t - ((b[0]-q[0])*d[0] + (b[1]-q[1])*d[1]) / dd)) if dd else t)
        ts = nts
    err = max(math.hypot(bez(c, t)[0]-q[0], bez(c, t)[1]-q[1]) for q, t in zip(pts, ts))
    return c, err

def fit_all(pts, tol=0.25):
    c, err = fit(pts)
    if err <= tol or len(pts) < 20:
        return [c]
    m = len(pts) // 2
    return fit_all(pts[:m+1], tol) + fit_all(pts[m:], tol)

def s_path(p=S, size=BOX):
    """The S as one closed path in a size x size square."""
    left, right = [], []
    for c, w0, w3 in skeleton(p):
        left += fit_all(offset(c, w0, w3, +1))
        right += fit_all(offset(c, w0, w3, -1))
    k = size / BOX
    ox, oy = (BOX - p["W"]) / 2, (BOX - p["H"]) / 2
    f = lambda q: f"{round((q[0] + ox) * k, 1):g} {round((q[1] + oy) * k, 1):g}"
    d = "M" + f(left[0][0])
    for c in left:
        d += "C" + f(c[1]) + " " + f(c[2]) + " " + f(c[3])
    back = [list(reversed(c)) for c in reversed(right)]
    d += "L" + f(back[0][0])
    for c in back:
        d += "C" + f(c[1]) + " " + f(c[2]) + " " + f(c[3])
    return d + "Z"

# ------------------------------------------------------------------ files

def svg(d, rounded=True, square=True, color=PAPER):
    rx = f' rx="{RADIUS}"' if rounded else ""
    bg = f'<rect width="{BOX}" height="{BOX}"{rx} fill="{INK}"/>' if square else ""
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {BOX} {BOX}"><title>State</title>{bg}<path d="{d}" fill="{color}"/></svg>\n'

def render(markup, px, path):
    chrome = os.environ.get("CHROME", "google-chrome")
    with tempfile.TemporaryDirectory() as tmp:
        page = pathlib.Path(tmp) / "p.html"
        sized = markup.replace("<svg ", f'<svg width="{px}" height="{px}" ', 1)
        page.write_text(f'<!DOCTYPE html><html><body style="margin:0;background:transparent">{sized}</body></html>')
        subprocess.run([chrome, "--headless=new", "--disable-gpu", "--hide-scrollbars", "--default-background-color=00000000",
                        "--force-device-scale-factor=1", f"--window-size={px},{px}", f"--screenshot={path}", page.as_uri()],
                       check=True, capture_output=True)

def main():
    from PIL import Image
    OUT.mkdir(parents=True, exist_ok=True)
    d = s_path()
    files = {
        "logo.svg": svg(d),                                  # the logo: rounded black square
        "logo-square.svg": svg(d, rounded=False),            # full-bleed, for places that round it themselves
        "mark.svg": svg(d, square=False, color="currentColor"),  # the S alone, in the text's colour
    }
    for name, text in files.items():
        (OUT / name).write_text(text)
    (OUT / "favicon.svg").write_text(files["logo.svg"])
    with tempfile.TemporaryDirectory() as tmp:
        big, full = pathlib.Path(tmp) / "r.png", pathlib.Path(tmp) / "f.png"
        render(files["logo.svg"], 1024, big)
        render(files["logo-square.svg"], 1024, full)
        rounded, square = Image.open(big).convert("RGBA"), Image.open(full).convert("RGB")
        def at(img, px, name):
            img.resize((px, px), Image.LANCZOS).save(OUT / name, optimize=True)
        at(rounded, 1024, "logo-1024.png")
        at(rounded, 512, "logo-512.png")
        at(rounded, 192, "icon-192.png")
        at(rounded, 512, "icon-512.png")
        at(square, 512, "icon-maskable-512.png")   # the S fits the maskable safe circle as it is
        at(square, 180, "apple-touch-icon.png")    # iOS rounds the corners itself and wants no alpha
        rounded.save(OUT / "favicon.ico", sizes=[(16, 16), (32, 32), (48, 48)])
    (OUT / "site.webmanifest").write_text(json.dumps({
        "name": "State", "short_name": "State",
        "icons": [
            {"src": "/icon-192.png", "sizes": "192x192", "type": "image/png"},
            {"src": "/icon-512.png", "sizes": "512x512", "type": "image/png"},
            {"src": "/icon-maskable-512.png", "sizes": "512x512", "type": "image/png", "purpose": "maskable"},
        ],
        "theme_color": INK, "background_color": INK, "display": "standalone",
    }, indent=2) + "\n")
    print(f"wrote {len(list(OUT.iterdir()))} files to {OUT.relative_to(ROOT)}; the S path:\n{d}")

if __name__ == "__main__":
    sys.exit(main())
