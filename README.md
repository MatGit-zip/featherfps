# FeatherFPS

A super lightweight FPS and hardware overlay for Windows, in the style of MSI Afterburner / RTSS. Written in Rust: one ~210 KB exe, no installer, no driver, no service.

![FeatherFPS running over vkQuake](docs/screenshot.png)

It shows:

- FPS and frame time
- Average and 1% low FPS over the last 10 seconds
- A frame time graph
- GPU load, temperature, power, clock and VRAM (NVIDIA), or GPU load only (AMD and Intel)
- CPU load and RAM in use

## Use

1. Download `featherfps.exe` from [Releases](https://github.com/MatGit-zip/featherfps/releases), or build it yourself.
2. Run it and accept the administrator prompt. Windows requires this for frame tracing.
3. Start a game. The overlay appears on whichever game is in the foreground and hides when there is none.

The exe is not code-signed, so SmartScreen may warn about it the first time.

| Shortcut | Action |
| --- | --- |
| `Ctrl+Shift+F10` | Show or hide the overlay |
| `Ctrl+Shift+F11` | Switch between full and FPS only |

Click the tray icon to pick a corner, edit the settings or exit. Settings live in `featherfps.ini` next to the exe. If the overlay shows up on a program that is not a game, add that program to `exclude`.

## How it works

Most overlays inject a DLL into the game and hook its rendering. FeatherFPS does not touch the game. It listens to the present events that Windows itself emits through [ETW](https://learn.microsoft.com/windows/win32/etw/about-event-tracing), the same source [PresentMon](https://github.com/GameTechDev/PresentMon) uses, and draws in its own click-through window.

- Direct3D 9 to 12 games are counted from their runtime's `Present` calls.
- OpenGL and Vulkan games are counted from the graphics kernel's present events.

Measured on an i7-13620H: 0% CPU with no game in front, and about 0.8% of one core with a game running at around 340 FPS. It uses about 25 MB of private memory while the overlay is showing.

## Limits

- **Exclusive fullscreen** games cover the overlay. Use borderless or windowed mode. FeatherFPS reminds you with a notification when you leave such a game.
- Having any window above a borderless game can make Windows compose the frame, which may add a little latency.
- There is no CPU temperature. Reading it requires a kernel driver.
- The GPU rows show the first NVIDIA GPU, even if the game runs on another one.
- Frames made by driver frame generation may not be counted.

## Build

Needs [Rust](https://rustup.rs) 1.88 or newer with the MSVC toolchain.

```
cargo build --release
cargo test
```

## Run without the administrator prompt

Add your account to the **Performance Log Users** group, then sign out and back in. From an administrator Command Prompt:

```
net localgroup "Performance Log Users" "%USERNAME%" /add
```

## License

[MIT](LICENSE)
