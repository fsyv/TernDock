# Windows video playback probe

From `rust/desktop-media`, build the example using the shared FFmpeg SDK. The
default SDK location is shown below. The example uses the production D3D11
decoder and presenter on a hidden HWND without saving any video.

```powershell
$env:TERNDOCK_FFMPEG_DIR = (Resolve-Path ../sunshine-player/.deps/ffmpeg-8.1.2-full_build-shared).Path
$env:PATH = "$env:TERNDOCK_FFMPEG_DIR\bin;$env:PATH"
cargo build --release --locked --features video --example playback
```

Send binary data to `target/release/examples/playback.exe h264 1920 1080 --require-hardware`.
Use `hevc` for H.265 or `av1` for AV1. Width and height specify the render target in pixels.
Each record contains a four-byte little-endian length followed by one complete
access unit, up to 16 MiB. Use Annex B with parameter sets for H.264 and
H.265, or low-overhead OBUs with an initial sequence header for AV1.
Close stdin to drain the decoder. The process fails on truncated input, missing
frames, GPU timeout, or any software decode with `--require-hardware`.

For a single uninterrupted moving scene, add `--require-continuous`.
After the first second, this measures intervals between completed submissions
that output pictures. A submission that produces no picture does not reset
the interval. The probe reports P95, maximum and the number of intervals of
at least 100 ms. Any such stall fails this check. Use separate runs for
idle desktops, background throttling and pause/resume. These timings include
gaps in the input stream. They do not measure physical monitor scan-out.
For fixed profiles, add `--target-fps 60` after `--require-continuous`.
The decoded dimensions must match the target and steady presenting submissions
must reach at least 95% of the requested rate.

The continuous probe records the slowest picture submission and the first
eight stalls. It prints them after playback so writing logs cannot stall
the pipe. Match the one-based `unit` against the sender into this player,
starting over when the player reopens. `interval_ms` includes any wait for
input. `submit_ms` measures the call for that unit alone. Within that call,
`send_ms` and `receive_ms` measure FFmpeg's decoder calls, `render_ms` covers
surface setup and color conversion, and `present_ms` covers DXGI Present.
These wall times can include CPU scheduling and driver waits. They exclude
some bookkeeping and do not force synchronization with the GPU. For codecs
with reordering the unit identifies the submission, not the source picture.

For a synthetic 16-bit black/white frame counter, add
`--verify-counter <x> <y> <pitch>`. The arguments give the first bit's
center and the horizontal distance between bit centers as fractions of the
source width and height. The most significant bit is on the left. The
counter must advance without wrapping. After one second the probe reads
back an image about twice per second, checks all 16 bits, and drops the
image. At least four samples must pass. Run throughput measurements
separately to exclude the GPU readback cost.

In counter mode the probe also checks unusually small access units for
black flashes between samples. Size alone does not fail the check. Append
`--compare-software` to feed a second, software decoder the same access
units and compare both counters at shorter intervals. This is a diagnostic
run. Its CPU load and extra GPU readbacks affect throughput.

Generate a short test pattern in memory from PowerShell with Python 3. The two
B-frames exercise end-of-stream reordering. Raw FFmpeg output needs framing.

```powershell
@'
import struct, subprocess
for codec, encoder, aud in [('h264', 'x264', 9), ('hevc', 'x265', 0x46)]:
    units = subprocess.check_output([
        'ffmpeg', '-nostdin', '-loglevel', 'error', '-f', 'lavfi', '-i',
        'testsrc2=size=1920x1080:rate=60', '-frames:v', '60',
        '-c:v', 'lib' + encoder, '-preset', 'ultrafast', '-' + encoder + '-params',
        'bframes=2:aud=1:repeat-headers=1', '-f', codec, 'pipe:1'
    ])
    marker = bytes([0, 0, 0, 1, aud])
    frames = [marker + part for part in units.split(marker)[1:]]
    assert len(frames) == 60 and units.startswith(marker)
    records = b''.join(struct.pack('<I', len(u)) + u for u in frames)
    subprocess.run(['target/release/examples/playback.exe', codec, '1920', '1080',
                    '--require-hardware'], input=records, check=True, timeout=20)
'@ | python -
```

Compare `units`, `decoded`, `hardware_decoded`, and `presented`. The last count
includes frames handed to the swap chain after either GPU or CPU conversion.
`drained` is the subset decoded on EOF. `render_fps` uses the time from the
first complete access unit to the final GPU fence, including subsequent pipe
waits. `submit_ms` measures time inside ordinary submit calls. After the first
second, `steady_submit_max_ms` records the longest such call, `peak_unit` its
one-based position, and `submits_ge_100ms` the number lasting at least 100 ms.
Compare the positions with producer waits. A blocked pipe can lag the decoder
by several units. These measurements exclude physical display refresh, user
input latency and encoder startup.
