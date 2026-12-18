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
- Let it render at least 100 fps, with V-Sync on the virtual display or a 100 fps cap: each frame
  the game presents is one frame on the goggles.
- Head tracking: `--head-tracking` sends the goggles' orientation to opentrack (FreeTrack / TrackIR games).

## How it works

[`eyepiece-capture/src/vdd.rs`](../crates/eyepiece-capture/src/vdd.rs) talks to the driver through its
device interface (`{00b41627-04c4-429e-a26e-0265cf50c8fa}`): ADD returns a display index, a keep-alive
UPDATE goes every 100 ms, REMOVE unplugs it. The protocol is documented by
[nomi-san/parsec-vdd](https://github.com/nomi-san/parsec-vdd) (reverse-engineered against driver 0.45).
The new display is found by its monitor ID (`PSCCDD0`), set to the mode with `ChangeDisplaySettingsEx`
(not saved), matched to its DXGI output by GDI name and captured like `--source dxgi`.

`cargo run --release -p eyepiece-capture --example virtual-display -- [seconds] [hz]` plugs a display in,
captures it without the goggles or FFmpeg and prints the frame rate and frame-interval spread;
`-- --setup [hz]` registers a mode (administrator).

Status: built and unit-tested; on hardware see the fork's pull request.
