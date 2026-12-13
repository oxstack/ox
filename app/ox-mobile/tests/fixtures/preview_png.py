"""A two-colour PNG and a check of the pixels the phone actually displayed."""
import struct
import subprocess
import time
import zlib


def write(path):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    header = struct.pack(">IIBBBBB", 120, 80, 8, 2, 0, 0, 0)
    row = b"\0" + bytes((255, 0, 216)) * 60 + bytes((0, 255, 87)) * 60
    path.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
                     + chunk(b"IDAT", zlib.compress(row * 80)) + chunk(b"IEND", b""))


def visible(simulator, deadline):
    if simulator.ios:
        # The caller polls for pixels for 60s. Two 45s simctl waits in one
        # poll could exhaust that window without observing a single frame
        # (#688). Use the same 20s as the successful diagnostic capture.
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return False
        try:
            simulator.screenshot("outside-preview", attempts=1, timeout=min(20, remaining))
        except subprocess.TimeoutExpired:
            return False
        png = simulator.artifacts / "outside-preview.png"
        bmp = simulator.artifacts / "outside-preview.bmp"
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return False
        try:
            subprocess.run(["sips", "--resampleHeightWidthMax", "600", "-s", "format", "bmp",
                            str(png), "--out", str(bmp)], check=True, timeout=min(15, remaining),
                           stdout=subprocess.DEVNULL)
        except subprocess.TimeoutExpired as error:
            bmp.unlink(missing_ok=True)
            print(f"::warning::iOS preview conversion: {error}", flush=True)
            return False
        raw = bmp.read_bytes()
        bmp.unlink()
        offset, = struct.unpack_from("<I", raw, 10)
        width, height = struct.unpack_from("<ii", raw, 18)
        bits, = struct.unpack_from("<H", raw, 28)
        assert bits in (24, 32), bits
        size = bits // 8
        stride = (width * size + 3) & ~3
        data = memoryview(raw)[offset:]
        red, blue = 2, 0
    else:
        simulator.screenshot("outside-preview")
        raw = subprocess.check_output([*simulator.adb, "exec-out", "screencap"], timeout=15)
        width, height, pixel_format = struct.unpack_from("<III", raw)
        assert pixel_format in (1, 2), pixel_format  # Android RGBA/RGBX 8888
        size, stride = 4, width * 4
        data = memoryview(raw)[-height * stride:]
        red, blue = 0, 2
    # Accept colour-space conversion by the compositor; require two adjacent
    # wide runs of the fixture colours on the same scanline.
    for y in range(0, abs(height), 3):
        left = right = gap = 0
        for x in range(0, width, 3):
            i = y * stride + x * size
            r, g, b = data[i+red], data[i+1], data[i+blue]
            if r > 200 and g < 85 and b > 150:
                left += 1
                right = gap = 0
            elif left >= 5 and r < 100 and g > 200 and b < 150:
                right += 1
                if right >= 5:
                    return True
            elif left >= 5 and right == 0 and gap < 2:
                gap += 1
            else:
                left = right = gap = 0
    return False
