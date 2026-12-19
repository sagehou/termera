# SPDX-License-Identifier: GPL-3.0-only
"""Validate hosted diagnostic samples and pair synthetic screenshots with #94."""

import csv
from html import escape
from math import isfinite
from statistics import median


REFERENCE = "03bbdcf0354644a33c11836003efe73ea4d882df"
DESIGN = f"https://raw.githubusercontent.com/sagehou/termera/{REFERENCE}/docs/design/p24-approved/"
PAIRS = (
    ("Workspace", "workspace-desktop", "06-ssh-ai-workbench"),
    ("Files", "files-dock", "03-ssh-local-files"),
    ("Conflict", "file-conflict-dock", "07-ssh-conflict"),
    ("Settings", "settings-page", "05-settings"),
)


def summarize(path, count):
    with path.open(encoding="utf-8-sig", newline="") as stream:
        rows = list(csv.DictReader(stream))
    if len(rows) != count or count < 2:
        raise ValueError("incomplete startup sample")
    elapsed = -1
    for row in rows:
        now = float(row["elapsed_s"])
        if not isfinite(now) or now <= elapsed or now < 0:
            raise ValueError("invalid sample time")
        elapsed = now
        if int(row["processes"]) < 1 or int(row["processes"]) != int(row["processes_read"]):
            raise ValueError("incomplete process tree")
    report = {}
    for key in ("private_bytes", "working_set_bytes", "cpu_cores", "gpu_committed_bytes"):
        values = [float(row[key]) for row in rows if row[key] != ""]
        if any(not isfinite(v) or v < 0 for v in values):
            raise ValueError(f"invalid {key}")
        if key in ("private_bytes", "working_set_bytes") and (len(values) != count or min(values) == 0):
            raise ValueError(f"missing {key}")
        report[key] = {"n": len(values), "median": median(values), "max": max(values)} if values else None
    return report


def comparison(sha):
    # Links resolve inside the extracted artifact. Only the public design PNGs
    # come from GitHub. Never put real profiles, logs or session data here.
    html = ['''<!doctype html><html lang="en"><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="referrer" content="no-referrer">
<title>Termera · Windows review</title>
<style>
:root { color-scheme: dark; font: 1rem system-ui; color: #eeece3; background: #191917 }
body { margin: 1.5rem auto; max-inline-size: 180rem; padding-inline: 1rem }
a { color: #decba0 } h1 { font-size: 1.35rem } h2 { font-size: 1rem }
section { display: grid; grid-template-columns: repeat(2,minmax(0,1fr)); gap: 1rem }
figure { margin: 0 } img { inline-size: 100%; margin-block-start: .5rem }
nav { display: flex; flex-wrap: wrap; gap: 1.25rem } code { overflow-wrap: anywhere }
@media (max-width: 48rem) { section { grid-template-columns: 1fr } }
</style><h1>Termera · Windows review</h1>''', f'<code>{escape(sha)}</code>']
    for scale in (100, 150):
        for lang in ("zh", "en"):
            folder = f"{scale}/"
            html.append(f'<h2>{lang} · {scale}%</h2><nav>')
            for label, view in (("Clean start", "01-clean"), ("SSH", "02-ssh"),
                                ("Transfers", "04-ssh-transfers"), ("Terminal settings", "08-settings-terminal"),
                                ("Transfer review", "09-transfer-review"),
                                ("Transfer settings", "10-settings-transfers"), ("Activity", "11-monitor")):
                html.append(f'<a href="{folder}{view}-{lang}.png">{label}</a>')
            html.append('</nav>')
            for title, reference, actual in PAIRS:
                html.append(f'<h3>{title}</h3><section>')
                for label, src in (("Approved #94", f"{DESIGN}{reference}.png"),
                                   ("Candidate", f"{folder}{actual}-{lang}.png")):
                    html.append(f'<figure><figcaption>{label}</figcaption><a href="{src}">'
                                f'<img alt="{title} · {label}" loading="lazy" src="{src}"></a></figure>')
                html.append('</section>')
    html.append('</html>')
    return '\n'.join(html)
