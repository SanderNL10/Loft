"""Draws Loft's icon family on one 24 px grid."""
import pathlib, sys
INK = "#1f1f21"
FILE = "M7.5 1.500h6.300a3 3 0 0 1 2.120.880l3.200 3.200a3 3 0 0 1 .880 2.120V19a3.500 3.500 0 0 1-3.500 3.500h-9A3.500 3.500 0 0 1 4 19V5a3.500 3.500 0 0 1 3.500-3.500Z"
FOLDER = "M76 168c0-33 25-58 58-58h52c19 0 34 8 45 22l12 16c5 6 11 9 19 9h112c35 0 62 27 62 62v116c0 38-29 67-67 67H143c-38 0-67-29-67-67Z"
C = dict(video="#8E98F5", image="#4FC3AE", audio="#EE86B7", archive="#F0C04F", app="#FF9466", system="#9A9AA1",
         document="#6DB6F2", code="#A2D266", game="#C58BF2", other="#77777D")
def fill(d): return f'<path d="{d}" fill="{INK}"/>'
def line(d, w=1.7): return f'<path d="{d}" fill="none" stroke="{INK}" stroke-width="{w}" stroke-linecap="round" stroke-linejoin="round"/>'
def dot(x, y, r): return f'<circle cx="{x}" cy="{y}" r="{r}" fill="{INK}"/>'
G = {
 "video": ("video", fill("M9.700 9.900c0-.900.950-1.450 1.720-1l5 2.950c.760.450.760 1.550 0 2l-5 2.950c-.770.450-1.720-.100-1.720-1Z")),
 "image": ("image", dot(9.300, 9.800, 1.500) + fill("M6.800 17.600l2.900-3.700a1 1 0 0 1 1.550-.030l1.250 1.480 1.900-2.550a1 1 0 0 1 1.620.020l1.900 2.750c.460.660-.010 1.570-.820 1.570H7.600c-.830 0-1.300-.900-.800-1.540Z".replace("17.600l", "17.560l"))),
 "audio": ("audio", line("M8 12v3M10.700 9.500v8M13.400 11v5M16.100 12.500v2", 1.800)),
 "archive": ("archive", line("M12 2.200v1.300M12 6v1.300M12 9.800v1.300", 2) + f'<rect x="9.800" y="13.200" width="4.400" height="5.400" rx="1.500" fill="{INK}"/>'),
 "disc": ("archive", f'<circle cx="12" cy="13" r="5" fill="{INK}"/><circle cx="12" cy="13" r="1.600" fill="{C["archive"]}"/>'),
 "backup": ("archive", line("M8.300 10.300a4.600 4.600 0 1 1-.700 4.200M8 7.500v3h3")),
 "app": ("app", f'<rect x="7" y="8.500" width="10" height="9" rx="2" fill="{INK}"/><rect x="8.700" y="11.600" width="6.600" height="4.200" rx=".800" fill="{C["app"]}"/>'),
 "system": ("system", f'<circle cx="12" cy="13" r="3.100" fill="none" stroke="{INK}" stroke-width="2"/>' + line("M12 8.300v1M12 16.700v1M7.300 13h1M15.700 13h1M8.700 9.700l.700.700M14.600 15.600l.700.700M8.700 16.300l.700-.700M14.600 10.400l.700-.700", 1.900)),
 "document": ("document", line("M8.200 10.300h7.600M8.200 13.500h7.600M8.200 16.700h4.200")),
 "pdf": ("document", fill("M8.700 8.300h6.600a.900.900 0 0 1 .900.900v8.600c0 .700-.800 1.100-1.350.650L12 16.100l-2.850 2.350c-.550.450-1.350.050-1.350-.650V9.200a.900.900 0 0 1 .900-.900Z")),
 "sheet": ("document", "".join(f'<rect x="{x}" y="{y}" width="4" height="3.900" rx="1" fill="{INK}"/>' for x in (7.500, 12.500) for y in (9, 13.900))),
 "font": ("document", line("M8.200 17.300l3.800-9 3.800 9M9.500 14.500h5", 1.800)),
 "code": ("code", line("M9.700 10l-2.800 3.200 2.800 3.200M14.300 10l2.800 3.200-2.800 3.200", 1.900)),
 "data": ("code", f'<ellipse cx="12" cy="9.700" rx="4.600" ry="1.900" fill="{INK}"/>' + line("M7.400 13c0 1 2.050 1.900 4.600 1.900s4.600-.900 4.600-1.900M7.400 16.300c0 1 2.050 1.900 4.600 1.900s4.600-.900 4.600-1.900", 1.700)),
 "game": ("game", fill("M10.400 8.600h3.200v2.800h2.800v3.200h-2.800v2.800h-3.200v-2.800H7.600v-3.200h2.800Z") + f'<path d="M10.400 8.600h3.200v2.800h2.800v3.200h-2.800v2.800h-3.200v-2.800H7.600v-3.200h2.800Z" fill="none" stroke="{INK}" stroke-width="1.200" stroke-linejoin="round"/>'),
 "model": ("game", line("M12 8.200l4.400 2.500v5L12 18.200l-4.400-2.500v-5ZM7.800 10.800L12 13.200l4.200-2.400M12 13.200v4.800", 1.500)),
 "shortcut": ("other", line("M9 16l6-6M10 9.700h5.200v5.200", 1.900)),
 "file": ("other", ""),
}
eyes = f'<rect x="7.400" y="10.700" width="2.500" height="5.200" rx="1.250" fill="{INK}"/><rect x="14.100" y="10.700" width="2.500" height="5.200" rx="1.250" fill="{INK}"/>'
F = {  # marks sit on the folder's front, centre 12, 13.300
 "folder": "", "folder-open": eyes,
 "users": dot(12, 10.900, 2.200) + fill("M7.900 17.200c.300-2.200 2-3.500 4.100-3.500s3.800 1.300 4.100 3.500c.050.400-.250.700-.650.700h-6.900c-.400 0-.700-.300-.650-.700Z"),
 "windows": "".join(f'<rect x="{x}" y="{y}" width="3.500" height="3.500" rx=".700" fill="{INK}"/>' for x in (8.100, 12.400) for y in (9.300, 13.600)),
 "programs": f'<rect x="7.400" y="9.300" width="9.200" height="7.900" rx="1.800" fill="{INK}"/><rect x="8.900" y="12" width="6.200" height="3.700" rx=".700" fill="#e9e9ec"/>',
 "downloads": line("M12 9.200v6.500M9.200 13.200l2.800 2.800 2.800-2.800", 1.900),
 "videos": fill("M10 10.300c0-.900.950-1.450 1.720-1l4.300 2.950c.700.450.700 1.450 0 1.900l-4.300 2.950c-.770.450-1.720-.100-1.720-1Z".replace("2.950c.700", "3.050c.700")),
 "pictures": dot(9.300, 10.600, 1.300) + fill("M7.300 17.200l2.500-3.200a.900.900 0 0 1 1.400 0l1.200 1.400 1.700-2.300a.900.900 0 0 1 1.450 0l1.600 2.500c.400.600 0 1.400-.700 1.400H8c-.750 0-1.150-.800-.700-1.300Z".replace("17.200l", "16.700l")),
 "music": dot(9.500, 16, 1.700) + dot(15, 14.900, 1.700) + line("M10.700 15.800V10.300l5.500-1.200v5.600", 1.600),
 "documents": line("M8.300 10.700h7.400M8.300 13.500h7.400M8.300 16.300h4.200", 1.600),
 "desktop": f'<rect x="7.300" y="9.200" width="9.400" height="6" rx="1.500" fill="{INK}"/>' + line("M10 17.300h4", 1.600),
 "appdata": line("M7.800 11h3.200M14.600 11h1.600M7.800 15.500h1.200M12.600 15.500h3.600", 1.600) + dot(12.800, 11, 1.600) + dot(10.800, 15.500, 1.600),
 "games": f'<rect x="7.200" y="10.300" width="9.600" height="6" rx="3" fill="{INK}"/><circle cx="14.300" cy="13.300" r=".900" fill="#e9e9ec"/><path d="M9.800 12.200v2.200M8.700 13.300h2.200" stroke="#e9e9ec" stroke-width="1" stroke-linecap="round"/>',
 "cloud": fill("M9.500 16.800a2.700 2.700 0 0 1-.300-5.380 3.400 3.400 0 0 1 6.500.880 2.300 2.300 0 0 1-.300 4.500Z"),
 "bin": line("M8.300 10.600h7.400M10.600 10.400V9.300h2.800v1.100M9.200 10.800l.450 6.200h4.700l.450-6.200", 1.500),
 "locked": f'<rect x="8.400" y="12.200" width="7.200" height="5" rx="1.400" fill="{INK}"/>' + line("M9.900 12v-1.200a2.100 2.100 0 0 1 4.200 0V12", 1.500),
}
def svg(b): return f'<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">{b}</svg>'
def folder(mark, color="#e9e9ec"): return svg(f'<path transform="translate(-3.800 -4.150) scale(.0632)" d="{FOLDER}" fill="{color}"/>{mark}')
def file(color, mark): return svg(f'<path d="{FILE}" fill="{color}"/>{mark}')
ICONS = {f"file-{k}": file(C[c], m) for k, (c, m) in G.items()} | {f"dir-{k}": folder(m) for k, m in F.items()}
if __name__ == "__main__":
    out = pathlib.Path(sys.argv[1]); out.mkdir(parents=True, exist_ok=True)
    for n, s in ICONS.items(): (out / f"{n}.svg").write_text(s + "\n", encoding="utf-8", newline="\n")
    print(len(ICONS))
