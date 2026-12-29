"""Cuts Loft's three text weights from Inter: digits all equally wide."""
import sys, pathlib
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer
from fontTools import subset
src, out = sys.argv[1], pathlib.Path(sys.argv[2]); out.mkdir(parents=True, exist_ok=True)
f = TTFont(src); print([(a.axisTag, a.minValue, a.defaultValue, a.maxValue) for a in f["fvar"].axes])
print(sorted({r.FeatureTag for r in f["GSUB"].table.FeatureList.FeatureRecord}))
for name, wght, css, opsz in [("Regular", 450, 400, 14), ("SemiBold", 620, 600, 14), ("Bold", 700, 700, 32)]:
    f = TTFont(src)
    axes = {a.axisTag for a in f["fvar"].axes}
    f = instancer.instantiateVariableFont(f, {k: v for k, v in dict(wght=wght, opsz=opsz, slnt=0).items() if k in axes})
    glyf, hmtx, cmap = f["glyf"], f["hmtx"], f.getBestCmap()
    digits = [cmap[c] for c in range(0x30, 0x3A)]
    wide = max(hmtx[g][0] for g in digits)
    for g in digits:
        old, lsb = hmtx[g]; shift = (wide - old) // 2
        glyph = glyf[g]
        if glyph.isComposite():
            for c in glyph.components: c.x += shift
        else: glyph.coordinates.translate((shift, 0))
        glyph.recalcBounds(glyf); hmtx[g] = (wide, lsb + shift)
    o = subset.Options(); o.layout_features = ["kern", "mark", "mkmk", "ccmp", "locl", "calt"]; o.name_IDs = ["*"]; o.notdef_outline = True; o.hinting = False
    s = subset.Subsetter(o); s.populate(unicodes=[*range(0x20, 0x250), *range(0x2B0, 0x530), *range(0x1E00, 0x1F00), *range(0x2000, 0x2070), *range(0x20A0, 0x20C0), 0x2122, 0x2190, 0x2191, 0x2192, 0x2193, 0x2212, 0xFFFD]); s.subset(f)
    n = f["name"]
    for i in (16, 17, 21, 22, 25): n.removeNames(nameID=i)
    n.names = [r for r in n.names if r.nameID not in (1, 2, 3, 4, 6)]
    fam = "Loft Sans"
    for i, v in {1: fam if css in (400, 700) else f"{fam} {name}", 2: "Bold" if css == 700 else "Regular", 3: f"LoftSans-{name}", 4: f"{fam} {name}", 6: f"LoftSans-{name}", 16: fam, 17: name}.items():
        n.setName(v, i, 3, 1, 0x409)
    f["OS/2"].usWeightClass = css; f["OS/2"].fsSelection = (f["OS/2"].fsSelection & ~0x61) | (0x20 if css == 700 else 0x40); f["head"].macStyle = 1 if css == 700 else 0
    p = out / f"LoftSans-{name}.ttf"; f.save(p); print(p.name, p.stat().st_size, wide)
