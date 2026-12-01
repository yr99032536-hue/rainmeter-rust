"""Check installed skin variants individually, without activating them or loading DLLs."""
import argparse
import csv
import re
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path


def is_skin(path):
    raw = path.read_bytes()
    encoding = "utf-16" if raw.startswith((b"\xff\xfe", b"\xfe\xff")) else "utf-8-sig"
    return re.search(r"(?im)^\s*(?:\[rainmeter\]|meter\s*=)", raw.decode(encoding, errors="replace"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("skins", type=Path)
    parser.add_argument("csv", type=Path)
    parser.add_argument("--baseline", type=Path, help="check the exact SkinIni paths of an earlier report")
    args = parser.parse_args()
    root, exe = args.skins.resolve(), args.exe.resolve(strict=True)
    if args.baseline:
        with args.baseline.open(encoding="utf-8-sig", newline="") as file:
            paths = [Path(row["SkinIni"]) for row in csv.DictReader(file)]
    else:
        paths = sorted(p.relative_to(root) for p in root.rglob("*.ini")
                       if not any(s.startswith("@") for s in p.relative_to(root).parts) and is_skin(p))

    with tempfile.TemporaryDirectory(prefix="rainmeter-check-") as temp:
        def check(item):
            index, path = item
            profile = Path(temp) / f"{index}.ini"
            try:
                siblings = sorted((root / path.parent).glob("*.ini"), key=lambda p: p.name.lower())
                active = siblings.index(root / path) + 1
                profile.write_text(f"[Rainmeter]\nSkinPath={root}\\\n[{path.parent}]\nActive={active}\n",
                                   encoding="utf-16")
                result = subprocess.run([str(exe), "--profile", str(profile), "--check"],
                                        capture_output=True, encoding="utf-8", errors="replace", timeout=20)
                messages = result.stderr.strip().replace(str(root) + "\\", "").splitlines()
                error = messages[-1] if messages and result.returncode else ""
                return path, result.returncode, error
            except (OSError, ValueError, subprocess.TimeoutExpired) as error:
                return path, -1, str(error)

        with ThreadPoolExecutor(max_workers=4) as pool:
            rows = list(pool.map(check, enumerate(paths)))
    with args.csv.open("w", encoding="utf-8-sig", newline="") as file:
        writer = csv.writer(file)
        writer.writerow(["SkinIni", "CheckExitCode", "FirstError"])
        writer.writerows(rows)
    print(f"{sum(code == 0 for _, code, _ in rows)} / {len(rows)} parsed")


if __name__ == "__main__":
    main()
