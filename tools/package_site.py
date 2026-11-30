"""Bundle the static product site and the sources needed to build it."""
from pathlib import Path
import hashlib
import shutil
import zipfile

from package import ROOT, OUT, archive


def main():
    site = ROOT / "showcase"
    static = site / "dist"
    if not (static / "index.html").is_file():
        raise SystemExit("Build showcase with npm run build before packaging.")
    downloads = static / "downloads"
    downloads.mkdir(exist_ok=True)
    products = ("PerchDesk-win-x64.zip", "PerchDesk-source.zip")
    for name in products:
        shutil.copy2(OUT / name, downloads / name)

    content = [p for p in static.rglob("*") if p.is_file()]
    published = OUT / "PerchDesk-site.zip"
    archive(published, [(p, p.relative_to(static)) for p in content])

    sources = []
    for p in site.iterdir():
        if p.name in {"dist", "node_modules", ".git", ".openai", "qa-results", "test-results", "playwright-report"}:
            continue
        if p.is_dir() and p.name in {"src", "public", "scripts", "tests", "qa", "licenses"}:
            sources.extend(f for f in p.rglob("*") if f.is_file() and "__pycache__" not in f.parts
                           and "downloads" not in f.relative_to(site).parts and f.suffix != ".pyc")
        if p.is_file() and (p.name in {".gitignore", "package.json", "package-lock.json", "index.html"}
                            or p.name.startswith(("vite.config.", "README", "LICENSE", "THIRD_PARTY"))):
            sources.append(p)
    site_source = OUT / "PerchDesk-site-source.zip"
    archive(site_source, [(p, p.relative_to(site)) for p in sources])

    bundles = (published, site_source)
    for path in bundles:
        with zipfile.ZipFile(path) as z:
            if z.testzip():
                raise SystemExit(f"Archive integrity failed for {path.name}")
    (OUT / "site-SHA256SUMS.txt").write_text(
        "".join(f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n" for p in bundles), encoding="ascii")


if __name__ == "__main__":
    main()
