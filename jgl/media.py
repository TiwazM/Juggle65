"""FFmpeg input: probing, 320x200 RGB frames at a fixed rate, PCM audio."""
import json
import shutil
import subprocess
from fractions import Fraction

import numpy as np

W, H = 320, 200


def _ff(name):
    p = shutil.which(name)
    if not p:
        raise SystemExit(f"{name} not found: install FFmpeg (e.g. brew install ffmpeg)")
    return p


def probe(path):
    out = subprocess.run(
        [_ff("ffprobe"), "-v", "error", "-show_streams", "-show_format", "-of", "json", path],
        capture_output=True, text=True)
    if out.returncode:
        raise SystemExit(f"ffprobe failed on {path}:\n{out.stderr}")
    j = json.loads(out.stdout)
    info = {"video": None, "audio": None,
            "duration": float(j.get("format", {}).get("duration", 0) or 0)}
    for s in j["streams"]:
        if s["codec_type"] == "video" and info["video"] is None:
            sar = s.get("sample_aspect_ratio", "1:1")
            if sar in ("0:1", "N/A", None):
                sar = "1:1"
            n, d = (int(x) for x in sar.split(":"))
            info["video"] = {"w": s["width"], "h": s["height"],
                             "sar": Fraction(n, d) if d else Fraction(1),
                             "rate": s.get("r_frame_rate", "0/1")}
            if not info["duration"] and s.get("duration"):
                info["duration"] = float(s["duration"])
        elif s["codec_type"] == "audio" and info["audio"] is None:
            info["audio"] = {"rate": int(s.get("sample_rate", 0)),
                             "channels": int(s.get("channels", 0))}
    if info["video"] is None:
        raise SystemExit(f"{path}: no video stream")
    return info


def scale_filter(info, mode="fit", par=1.0):
    """ffmpeg filter producing 320x200 for 'fit' (letterbox), 'fill'
    (crop) or 'stretch'.  par = displayed width/height of one MEGA65 pixel."""
    v = info["video"]
    dar = v["w"] * float(v["sar"]) / v["h"]       # display aspect of the source
    a = dar / par                                  # aspect in MEGA65 pixels
    if mode == "stretch":
        return f"scale={W}:{H}:flags=lanczos"
    if mode == "fit":
        if a >= W / H:
            w, h = W, max(2, int(round(W / a / 2)) * 2)
        else:
            w, h = max(2, int(round(H * a / 2)) * 2), H
        return (f"scale={w}:{h}:flags=lanczos+accurate_rnd,"
                f"pad={W}:{H}:{(W - w) // 2}:{(H - h) // 2}:black")
    if mode == "fill":
        if a >= W / H:
            w, h = int(round(H * a / 2)) * 2, H
        else:
            w, h = W, int(round(W / a / 2)) * 2
        return (f"scale={w}:{h}:flags=lanczos+accurate_rnd,"
                f"crop={W}:{H}:{(w - W) // 2}:{(h - H) // 2}")
    raise ValueError(mode)


def video_frames(path, fps, info, mode="fit", par=1.0, start=None, duration=None):
    """Generator of (200, 320, 3) uint8 RGB frames at the rate fps (Fraction)."""
    vf = f"fps={fps.numerator}/{fps.denominator}," + scale_filter(info, mode, par) + ",format=rgb24"
    cmd = [_ff("ffmpeg"), "-v", "error", "-nostdin"]
    if start:
        cmd += ["-ss", str(start)]
    cmd += ["-i", path]
    if duration:
        cmd += ["-t", str(duration)]
    cmd += ["-an", "-vf", vf, "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE)
    size = W * H * 3
    try:
        while True:
            b = p.stdout.read(size)
            if len(b) < size:
                break
            yield np.frombuffer(b, np.uint8).reshape(H, W, 3)
    finally:
        p.stdout.close()
        p.wait()


def audio_pcm(path, rate, channels, start=None, duration=None):
    """int16 array (samples, channels) resampled to rate."""
    cmd = [_ff("ffmpeg"), "-v", "error", "-nostdin"]
    if start:
        cmd += ["-ss", str(start)]
    cmd += ["-i", path]
    if duration:
        cmd += ["-t", str(duration)]
    cmd += ["-vn", "-ac", str(channels), "-ar", str(rate),
            "-af", "aresample=resampler=soxr:precision=28",
            "-f", "s16le", "-acodec", "pcm_s16le", "-"]
    out = subprocess.run(cmd, capture_output=True)
    if out.returncode:
        raise SystemExit(f"ffmpeg audio decode failed:\n{out.stderr.decode()}")
    a = np.frombuffer(out.stdout, "<i2").reshape(-1, channels)
    return a


def to_8bit(a16, seed=1):
    """int16 -> int8 with TPDF dither."""
    rng = np.random.default_rng(seed)
    d = rng.integers(-128, 128, a16.shape) + rng.integers(-128, 128, a16.shape)
    v = (a16.astype(np.int32) + d + 128) >> 8
    return np.clip(v, -128, 127).astype(np.int8)
