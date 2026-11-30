#!/usr/bin/env python3
"""Genera `latest.json`, el manifiesto del actualizador de Davusic.

Recorre la carpeta con los paquetes de una release y, por cada paquete firmado
(con su `.sig` al lado, creado con `cargo tauri signer sign`), añade la entrada
de su plataforma. La app lo lee desde
https://github.com/<repo>/releases/latest/download/latest.json y elige el
paquete según cómo se instaló: binario suelto, AppImage, .deb, NSIS o MSI.

Uso:
  scripts/updater-manifest.py --dist dist --repo davito-03/davusic --tag v0.1.7 \\
      [--notes-file notas.txt] [--out dist/latest.json]
"""
import argparse
import datetime
import json
import pathlib
import sys
import urllib.parse

ROOT = pathlib.Path(__file__).resolve().parent.parent

# Clave de plataforma del actualizador de Tauri y cómo reconocer su paquete.
# Sin tipo de paquete conocido (binario compilado con `cargo build`, como el de
# scripts/install.sh) el actualizador busca la clave genérica `linux-x86_64`.
RULES = [
    ("linux-x86_64", lambda name: name == "davusic-linux-x86_64"),
    ("linux-x86_64-appimage", lambda name: name.endswith(".AppImage")),
    ("linux-x86_64-deb", lambda name: name.endswith(".deb")),
    ("linux-x86_64-rpm", lambda name: name.endswith(".rpm")),
    ("windows-x86_64-nsis", lambda name: name.endswith("-setup.exe")),
    ("windows-x86_64-msi", lambda name: name.endswith(".msi")),
]
# En Windows, una instalación sin tipo conocido recibe el instalador NSIS.
ALIASES = {"windows-x86_64": "windows-x86_64-nsis"}


def build_manifest(dist, repo, tag, notes, now=None):
    version = tag.lstrip("vV")
    platforms = {}
    for path in sorted(p for p in dist.rglob("*") if p.is_file()):
        if path.suffix == ".sig":
            continue
        signature_file = path.with_name(path.name + ".sig")
        if not signature_file.is_file():
            continue
        for key, matches in RULES:
            if not matches(path.name):
                continue
            if key in platforms:
                raise SystemExit(f"Hay dos paquetes para {key}: {path.name}")
            platforms[key] = {
                "signature": signature_file.read_text(encoding="utf-8").strip(),
                "url": "https://github.com/{}/releases/download/{}/{}".format(
                    repo, urllib.parse.quote(tag), urllib.parse.quote(path.name)
                ),
            }
    for alias, source in ALIASES.items():
        if source in platforms and alias not in platforms:
            platforms[alias] = platforms[source]
    now = now or datetime.datetime.now(datetime.timezone.utc)
    return {
        "version": version,
        "notes": notes.strip(),
        "pub_date": now.replace(microsecond=0).isoformat().replace("+00:00", "Z"),
        "platforms": platforms,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--dist", required=True, type=pathlib.Path)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--notes-file", type=pathlib.Path)
    parser.add_argument("--out", type=pathlib.Path)
    args = parser.parse_args()

    expected = json.loads((ROOT / "tauri.conf.json").read_text(encoding="utf-8"))["version"]
    if args.tag.lstrip("vV") != expected:
        raise SystemExit(
            f"El tag {args.tag} no coincide con la versión de tauri.conf.json ({expected})."
        )
    notes = args.notes_file.read_text(encoding="utf-8") if args.notes_file else ""
    manifest = build_manifest(args.dist, args.repo, args.tag, notes)
    if not manifest["platforms"]:
        print("No hay paquetes firmados: no se genera latest.json.", file=sys.stderr)
        return 0
    out = args.out or args.dist / "latest.json"
    out.write_text(json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"{out}: {', '.join(sorted(manifest['platforms']))}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
