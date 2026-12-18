# The goggles as a second screen (Windows)

The `virtual` source, the default on Windows in this fork, makes the goggles a monitor of their own. While a
session runs, eyepiece-pc plugs in a virtual 1920x1080 display at the stream's frame rate (100 Hz by default,
the goggles' panel rate), captures it with Desktop Duplication and streams it unscaled. Windows sees an
extra monitor: drag windows onto it, or start a game or simulator on it. When the session stops the display
is removed, and if eyepiece-pc crashes the driver removes it about a second later by itself.

## Setup, once

1. Install the **Parsec Virtual Display Driver** 0.45 (signed; an administrator's installer):
   <https://builds.parsec.app/vdd/parsec-vdd-0.45.0.0.exe>. It adds nothing that runs on its own: the
   display exists only while eyepiece-pc asks for it.
2. Start eyepiece-pc. 100 Hz is not one of the driver's built-in rates (24, 30, 60, 144, 240 at 1920x1080),
   so the first start asks Windows for administrator rights once: it writes the mode to
   `HKLM\SOFTWARE\Parsec\vdd\<slot>` (`width`, `height`, `hz`) and restarts the driver's adapter.
   `eyepiece-pc --virtual-display-setup [--fps N]` does the same by itself (as administrator).

`--fps 60` (or 144, 240) needs no setup.

## Flying a simulator

- Start the simulator in fullscreen on the virtual display (Windows: Settings > Display shows it as a
  second monitor; Win+Shift+Arrow moves a window there).
- Let it render at least 100 fps, ideally capped at 100 by the game's or the driver's frame limiter.
  V-Sync does not cap it: a virtual display is not paced by its refresh rate (a V-Sync window on the
  100 Hz display presented 240 times a second, the main monitor's rate, in the test below), so
  eyepiece-pc picks 100 of the frames.
- Head tracking: `--head-tracking` sends the goggles' orientation to opentrack (FreeTrack / TrackIR games).

## How it works

[`eyepiece-capture/src/vdd.rs`](../crates/eyepiece-capture/src/vdd.rs) talks to the driver through its
device interface (`{00b41627-04c4-429e-a26e-0265cf50c8fa}`): ADD returns a display index, a keep-alive
UPDATE goes every 100 ms, REMOVE unplugs it. The protocol is documented by
[nomi-san/parsec-vdd](https://github.com/nomi-san/parsec-vdd) (reverse-engineered against driver 0.45).
The new display is found by its monitor ID (`PSCCDD0`) among the display paths (`QueryDisplayConfig`).
Windows does not always extend the desktop to it, so it is added with `SetDisplayConfig`, keeping the
other displays' paths. It is then set to the mode with `ChangeDisplaySettingsEx` (retried: a display just
plugged in is sometimes refused for a moment), matched to its DXGI output by GDI name and captured like
`--source dxgi`.

`cargo run --release -p eyepiece-capture --example virtual-display -- [--animate] [seconds] [hz] [capture fps]`
plugs a display in, captures it without the goggles or FFmpeg and prints the frame rate and
frame-interval spread. `--animate` puts a borderless Direct3D window on it that presents every frame
with V-Sync, as a game in borderless fullscreen does. `-- --setup [hz]` registers a mode (administrator).

## Measured

Windows 11, RTX 3090, Parsec VDD 0.45, main monitor 5120x1440 at 240 Hz, `--animate`:

| Virtual display | Capture rate asked | Frames captured | Interval p50 / p95 / max |
|---|---|---|---|
| 1920x1080 100 Hz (registered) | 100 fps | 99.6 fps | 8.9 / 12.9 / 13.5 ms |
| 1920x1080 100 Hz (registered) | unlimited | 163.6 fps | 5.5 / 8.5 / 9.6 ms |
| 1920x1080 144 Hz (preset) | unlimited | 100.0 fps | 7.6 / 24.7 / 50.5 ms |

The display came up in 0.7–2.1 s, five starts in a row.

With the goggles (DJI Goggles 3, tinkerglass 0.5.0, NVENC H.264), a drone simulator (Unreal Engine,
windowed fullscreen) on the virtual display, GPU at 99 %: 100 fps captured, sent and shown, none skipped
or dropped; capture to shown p50 15.5 ms, p95 22 ms (encode 4.4 ms, goggles decode 3.2 ms), five 2 s
samples. The same simulator on the 5120x1440 main monitor at up to 240 fps left the encoder waiting
for the GPU (31 ms per frame): the stream fell to about 25 fps at 80 ms. Keep the game on the
virtual display only.
