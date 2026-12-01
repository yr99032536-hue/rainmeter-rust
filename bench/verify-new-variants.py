"""Run newly parsable variants, each in a copy of its suite and a separate Windows process."""
import argparse
import csv
import ctypes as ct
from ctypes import wintypes as wt
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import re


def api(dll, name, result, *args):
    func = getattr(dll, name)
    func.restype, func.argtypes = result, args
    return func


ui, gdi = ct.WinDLL("user32"), ct.WinDLL("gdi32")
find = api(ui, "FindWindowW", wt.HWND, wt.LPCWSTR, wt.LPCWSTR)
visible = api(ui, "IsWindowVisible", wt.BOOL, wt.HWND)
rect = api(ui, "GetClientRect", wt.BOOL, wt.HWND, ct.POINTER(wt.RECT))
send_timeout = api(ui, "SendMessageTimeoutW", wt.LPARAM, wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM,
                   wt.UINT, wt.UINT, ct.POINTER(ct.c_size_t))
paint = api(ui, "PrintWindow", wt.BOOL, wt.HWND, wt.HDC, wt.UINT)
newdc = api(gdi, "CreateCompatibleDC", wt.HDC, wt.HDC)
bitmap = api(gdi, "CreateDIBSection", wt.HBITMAP, wt.HDC, ct.c_void_p, wt.UINT,
             ct.POINTER(ct.c_void_p), wt.HANDLE, wt.DWORD)
select = api(gdi, "SelectObject", wt.HGDIOBJ, wt.HDC, wt.HGDIOBJ)
release = api(gdi, "DeleteObject", wt.BOOL, wt.HGDIOBJ)
drop_dc = api(gdi, "DeleteDC", wt.BOOL, wt.HDC)


def send(hwnd, msg, wp=0, lp=0):
    if not send_timeout(hwnd, msg, wp, lp, 2, 3000, ct.byref(ct.c_size_t())):
        raise RuntimeError("Widget did not respond to probe")


def frame(hwnd):
    area = wt.RECT()
    if not rect(hwnd, ct.byref(area)):
        raise RuntimeError("Missing client rectangle")
    w, h = area.right, area.bottom
    if not (0 < w <= 4096 and 0 < h <= 4096):
        raise RuntimeError(f"Unexpected window size {w}x{h}")
    import struct
    info = ct.create_string_buffer(struct.pack("<IiiHHIIiiII", 40, w, -h, 1, 32, 0, 0, 0, 0, 0, 0))
    dc, ptr = newdc(None), ct.c_void_p()
    dib = bitmap(dc, info, 0, ct.byref(ptr), None, 0)
    if not dib:
        drop_dc(dc)
        raise RuntimeError("Could not create capture bitmap")
    old = select(dc, dib)
    try:
        if not paint(hwnd, dc, 3):
            raise RuntimeError("PrintWindow failed")
        gdi.GdiFlush()
        data = ct.string_at(ptr, w * h * 4)
        colors = len(set(memoryview(data).cast("I")))
        return dict(width=w, height=h, colors=colors, hash=hashlib.sha256(data).hexdigest())
    finally:
        select(dc, old)
        release(dib)
        drop_dc(dc)


def snapshot(hwnd, trace):
    send(hwnd, 0x8053)
    lines = trace.read_text(encoding="utf-8").rsplit("snapshot\t", 1)[-1].splitlines()
    state = dict(tick=int(lines[0]), samples={}, meters={})
    for line in lines[1:]:
        fields = line.split("\t")
        if fields[0] == "sample" and len(fields) == 4:
            state["samples"][fields[1]] = [float(fields[2]), fields[3]]
        if fields[0] == "surface" and len(fields) == 8:
            state["meters"][fields[1]] = [fields[2] == "true", *map(int, fields[3:7]), fields[7]]
    return state


def packed(x, y):
    return ((y & 65535) << 16) | (x & 65535)


def behavior(hwnd, trace, skin, state):
    meters = state["meters"]

    def point(name):
        shown, x, y, w, h, _ = meters[name]
        if not shown or w <= 0 or h <= 0:
            raise ValueError(f"{name} has no hit area")
        return x + min(w // 2, 4), y + min(h // 2, 4)

    def click(name):
        send(hwnd, 0x0202, 0, packed(*point(name)))
        time.sleep(.2)
        return snapshot(find("RainmeterRustWidget", str(skin)), trace)["meters"]

    if "feed" in state["samples"] and "item1" in meters and "bgee" in meters:
        x, y = point("bgee")
        def page(data):
            return sorted(k for k, v in data.items() if v[0] and re.fullmatch("item[0-9]+", k))
        p0 = page(meters)
        pages = []
        changes_variant = bool(re.search(r"(?im)^MouseScrollDownAction\s*=\s*\[!ActivateConfig",
                                         skin.read_text(encoding="utf-8-sig", errors="replace")))
        for direction in (1, -1):
            send(hwnd, 0x020a, (direction * 120 & 65535) << 16, packed(x - 6000, y - 6000))
            time.sleep(.12)
            if direction < 0 and changes_variant:
                choices = sorted(skin.parent.glob("*.ini"), key=lambda p:p.name.lower())
                following = choices[(choices.index(skin)+1) % len(choices)]
                return {"test":"feed scroll and variant switch", "passed": pages[0] != p0 and
                        bool(find("RainmeterRustWidget", str(following))), "pages":[p0,*pages]}
            pages.append(page(snapshot(hwnd, trace)["meters"]))
        populated = any(state["samples"].get(k, [0,""])[1].strip() for k in ("measureitem1", "measureitem2"))
        return {"test":"feed scroll forward and back","passed":pages[0] != p0 and pages[1] == p0,
                "remote_titles":populated, "pages":[p0,*pages]}
    if skin.name.lower() == "picker.ini":
        name = "worldclock" if "worldclock" in meters else "clock"
        before = meters[name][5]
        settings = skin.parent / "UserVariables.inc"
        old = settings.read_bytes()
        result = click(name)
        changed = result[name][5] != before
        return {"test":"picker click saves setting and changes icon opacity",
                "passed":settings.read_bytes() != old and changed}
    if skin.name == "Welcome.ini" and "solidoverlay" in meters and "start" in meters:
        changed = click("start")
        return {"test":"welcome advances to next page","passed": meters["start"][0] and not changed["start"][0]
                and any(v[0] and not meters.get(k,[False])[0] for k,v in changed.items())}
    if skin.name == "Config.ini" and "1b" in meters and "arial" in meters:
        if any("#" in v[5] and v[0] for v in meters.values()):
            return {"test":"configuration resources resolve","passed":False,"reason":"unresolved visible text"}
        return {"test":"font menu opens on click", "passed":not meters["arial"][0] and click("1b")["arial"][0]}
    if skin.name == "Day.ini" and "meterweekday" in meters:
        value = meters["meterweekday"][5]
        return {"test":"weekday label renders a date", "passed": bool(value.strip()) and "#" not in value}
    if "second" in state["samples"] and "measureclockhm" in state["samples"]:
        return {"test":"clock time reaches text meter","passed": bool(meters.get("time",[False,0,0,0,0,""])[5].strip())
                and any(ch.isdigit() for ch in meters["time"][5])}
    return None


def run_one(exe, skins, rel, case, plugin_dirs):
    skin = skins / rel
    profile, trace, stderr = (case / name for name in ("Rainmeter.ini", "trace.tsv", "stderr.txt"))
    configs = sorted(skin.parent.glob("*.ini"), key=lambda p: p.name.lower())
    index = configs.index(skin) + 1
    profile.write_text(f"[Rainmeter]\nSkinPath={skins}\\\n[{rel.parent}]\nActive={index}\n"
                       "WindowX=-6000\nWindowY=-6000\nKeepOnScreen=0\n", encoding="utf-16")
    args = [str(exe), "--profile", str(profile), "--profile-trace", str(trace)]
    for path in plugin_dirs:
        args.extend(["--plugin-dir", str(path)])
    with stderr.open("wb") as errors:
        proc = subprocess.Popen(args, stderr=errors, stdout=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 6
            hwnd = None
            while time.monotonic() < deadline and proc.poll() is None:
                hwnd = find("RainmeterRustWidget", str(skin))
                if hwnd and visible(hwnd):
                    break
                time.sleep(.04)
            if not hwnd or not visible(hwnd):
                detail = trace.read_text(encoding="utf-8") if trace.is_file() else ""
                errors = [s for s in detail.splitlines() if s.startswith("error\t")]
                raise RuntimeError(errors[-1].split("\t")[-1] if errors else
                                   f"No visible window, process status {proc.poll()}")
            first = snapshot(hwnd, trace)
            before = frame(hwnd)
            time.sleep(.35)
            send(hwnd, 0x0113, 1)
            second = snapshot(hwnd, trace)
            after = frame(hwnd)
            if proc.poll() is not None or second["tick"] <= first["tick"]:
                raise RuntimeError("Widget did not complete another update")
            (case / "states.json").write_text(json.dumps([first, second], ensure_ascii=False), encoding="utf-8")
            try:
                check = behavior(hwnd, trace, skin, second)
            except (KeyError, ValueError, RuntimeError) as error:
                check = {"test":"interaction","passed":False,"reason":str(error)}
            return dict(window=True, behavior=check, colors=after["colors"], size=[after["width"], after["height"]],
                        tick=True, frame_changed=before["hash"] != after["hash"],
                        measures=list(second["samples"]), visible_meters=sum(v[0] for v in second["meters"].values()))
        finally:
            if proc.poll() is None:
                proc.terminate()
            proc.wait(timeout=5)


def read_results(path):
    with path.open(encoding="utf-8-sig", newline="") as file:
        return {row["SkinIni"]: row["CheckExitCode"] == "0" for row in csv.DictReader(file)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ["exe", "skins", "before", "after", "output"]:
        parser.add_argument(arg, type=Path)
    args = parser.parse_args()
    before, after = read_results(args.before), read_results(args.after)
    paths = [Path(p) for p in before if not before[p] and after[p]]
    plugin_dirs = [Path(os.environ["APPDATA"]) / "Rainmeter/Plugins",
                   Path(os.environ["ProgramFiles"]) / "Rainmeter/Plugins"]
    evidence = Path(tempfile.mkdtemp(prefix="rr-skin-live-"))
    print(f"Local evidence: {evidence}", flush=True)
    results = []
    for i, path in enumerate(paths):
        case = evidence / str(i)
        case.mkdir()
        with tempfile.TemporaryDirectory(prefix="rr-skin-copy-") as tmp:
            skins = Path(tmp) / "Skins"
            shutil.copytree(args.skins / path.parts[0], skins / path.parts[0])
            try:
                result = run_one(args.exe.resolve(), skins, path, case, plugin_dirs)
            except (OSError, RuntimeError, ValueError, subprocess.TimeoutExpired) as error:
                result = dict(window=False, error=str(error).replace(str(skins), "<Skins>"))
        results.append(dict(skin=str(path), **result))
        args.output.write_text(json.dumps(results, indent=2, ensure_ascii=False), encoding="utf-8")
    print(f"{sum(r['window'] for r in results)} / {len(results)} visible and responsive")


if __name__ == "__main__":
    main()
