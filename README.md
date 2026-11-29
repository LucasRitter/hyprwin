<img src="assets/icon.svg" width="64" height="64" alt="">

# HyprWin

HyprWin is a Rust window manager for Windows inspired by Hyprland. It tiles resizable windows with binary space partitioning (BSP) and animates changes to their positions and sizes.

## Build and run

Install Rust for Windows and the Visual Studio C++ Build Tools with the Windows SDK. Build from the project directory, then start HyprWin as a regular user.

```powershell
cargo build --release --locked
.\target\release\hyprwin.exe
```

Open `hyprwin.exe` from File Explorer to start it in the system tray. Use the tray's Exit command or `Win+Ctrl+Q` to quit and restore managed windows. If you launch HyprWin from a console, you can also press `Ctrl+C` there.

HyprWin uses each monitor's Windows work area and leaves room for the taskbar. Its numbered workspaces operate within the current Windows desktop. Dialogs, fixed-size windows, and elevated apps stay under Windows control.

## System tray

Right-click the HyprWin icon in the Windows notification area. If needed, open the taskbar's hidden icons.

| Menu item | Action |
| --- | --- |
| Toggle Tiling | Release managed windows and reveal hidden workspaces. Select again to resume tiling. |
| Toggle Diagnostics | Show or hide live monitor, workspace, and window status. |
| Toggle Animations | Switch between animated transitions and immediate moves. |
| Start on Login | Register or remove HyprWin for the current Windows user's next sign-in. |
| Exit | Quit HyprWin and restore managed windows. |

Start on Login saves the current executable and any explicit `--config` path. It omits `--only-pid` and `--ipc-http` flags. If you move the executable or config, turn the setting off and back on from the new location. Windows Startup Apps settings can also control whether the entry runs.

## Controls

| Shortcut | Action |
| --- | --- |
| `Win+Alt+Space` | Toggle the focused window between tiled and floating |
| `Win+F` | Toggle borderless fullscreen within the current monitor's work area |
| `Win+Alt+Arrow` | Focus a window in that direction |
| `Win+Alt+Shift+Arrow` | Swap the focused tile with a neighboring tile |
| `Win+Ctrl+1–9` | Switch the current monitor's workspace |
| `Win+Ctrl+Shift+1–9` | Move the focused window to the specified workspace on that monitor |
| `Win+Ctrl+Q` | Quit |

Drag a managed window by its title bar or hold `Win` and drag with the left mouse button. The surrounding tiles move to preview the new slot. Release the mouse button to place the window. To retile a floating window, drag it to the edge of an existing tile.

When you minimize a tiled window, the other tiles expand into its space. Restore the window to recover its former split or take a tile near its former position.

To snap a window to half the usable work area, drop it within 16 pixels of a monitor's left, right, top, or bottom edge. The other tiles move into the opposite half. If that half is empty, the next tiled window fills it. At a corner, the nearest edge wins. Left or right wins a tie.

The floating and fullscreen shortcuts follow the CachyOS Hyprland defaults. Configured shortcuts take precedence over overlapping Windows shortcuts while HyprWin is running. Change bindings in Lua to keep a Windows shortcut. [CachyOS keybindings](https://github.com/CachyOS/wiki/blob/next/src/content/docs/configuration/desktop_environments/hyprland.mdx#keybinds)

## Control HyprWin from another application

Start HyprWin, then run these commands from a second PowerShell window.

```powershell
.\hyprwin.exe send workspace 3
.\hyprwin.exe send status
.\hyprwin.exe send subscribe
```

| Command | Effect |
| --- | --- |
| `workspace 1–9` | Switch the current monitor's workspace. |
| `move-to-workspace 1–9` | Move the focused window to another workspace on its monitor. |
| `focus left\|right\|up\|down` | Focus the neighboring tile. |
| `swap left\|right\|up\|down` | Swap the focused tile with its neighbor. |
| `toggle-float` | Toggle the focused window between tiled and floating. |
| `toggle-fullscreen` | Toggle borderless fullscreen for the focused window. |
| `status` | Read each monitor's active workspace, the current monitor, the focused managed window and its floating and fullscreen state, and the tiling and animation settings. |
| `subscribe` | Receive the current status and subsequent changes. Press Ctrl+C to stop the CLI subscriber. |

The current monitor follows the focused managed window, then the cursor, then the first available monitor. Monitor and window IDs are hexadecimal strings that represent Windows handles. An unavailable current monitor or focused managed window appears as JSON `null`. When no managed window has focus, `focused_floating` and `focused_fullscreen` also appear as `null`.

### Windows named pipe

Run `hyprwin pipe-name` to get the full pipe path. Connect to that pipe from the same Windows user and session. Write one UTF-8 command line per connection, with the prefix `v1 ` and a final LF. The complete line can be up to 128 bytes. For example, send `v1 workspace 3` followed by LF.

Read one JSON line and close the connection after a command. A successful mutation returns `{"ok":true}`. The status reply also includes a `status` object. A failure returns `{"ok":false,"error":"invalid_arguments"}` with a stable error code. The CLI also returns a nonzero exit code on failure.

After `v1 subscribe`, keep reading JSON lines. The first event has type `snapshot`, followed by `changed` events in sequence order. Each carries a `sequence` and the complete `status`. If a subscriber falls behind, the server sends a `resync` event with the latest status. Idle streams send a `heartbeat` about every five seconds. Reconnect to receive a fresh snapshot.

### Loopback HTTP

Start HyprWin with `--ipc-http 8765` to bind to `127.0.0.1:8765`. Use port `0` to let Windows select a free port. Copy the endpoint and per-launch bearer token from the HyprWin console.

```powershell
$base = "http://127.0.0.1:8765"
$token = "<token from the HyprWin console>"
curl.exe -H "Authorization: Bearer $token" --data-binary "v1 workspace 3" "$base/v1/command"
curl.exe -H "Authorization: Bearer $token" --no-buffer "$base/v1/events"
```

Send commands as a UTF-8 text body to `POST /v1/command` with a `Content-Length` header. Use `GET /v1/events` to subscribe. It sends the same event JSON in Server-Sent Events `data` frames. HTTP returns 400 for invalid requests, 401 for invalid credentials, 409 for a command that cannot run, and 503 when the service is busy or unavailable.

Common command errors include `tiling_paused`, `resize_in_progress`, `no_monitor`, `no_focused_window`, `no_neighbor`, `focus_failed`, and `fullscreen_failed`. A workspace switch reports success when HyprWin updates its active workspace. Windows may apply visibility and focus changes asynchronously. If a reply times out, query status before retrying a command that toggles state.

## Lua configuration

HyprWin loads `init.lua` from `~/.config/hyprwin` (`%USERPROFILE%\.config\hyprwin`) or falls back to `hyprwin.lua`. If neither file exists, HyprWin creates the missing files from [examples/config](examples/config) and loads the new `init.lua`. Use `--config PATH` to load a different config folder or Lua file and skip default setup. Restart HyprWin after changes.

Use Lua 5.4 `require` in the entry file or in a module. HyprWin resolves `require("bar")` to `bar.lua` or `bar/init.lua` in the config folder. Dots separate folders, so `require("layout.bsp")` loads `layout/bsp.lua` or `layout/bsp/init.lua`. Return the values that other files need. The example loads `bar.lua` and `bsp.lua` from `init.lua`, and `bsp.lua` imports `constants.lua`.

Return one Lua table. Omit a setting to use its default. `layout = "bsp"` selects the initial layout. Set `animation_duration_ms = 0` for immediate moves. Use `float_rules` to list executable names that should start floating. If you supply `bindings`, provide the complete set of shortcuts you want.

HyprWin reloads the entry file and its Lua modules when they change. If a reload fails, HyprWin keeps the last valid settings and shows the error in tray diagnostics. Updated float rules apply when HyprWin starts managing a window.

Set `easing` to `"linear"`, `"ease_in_out_cubic"`, or `"ease_out_cubic"` (the default). For a custom cubic Bézier curve, supply four numbers in `{ x1, y1, x2, y2 }` order. Each number must be between 0 and 1.

HyprWin paces animations, modifier dragging, and neighboring tile adjustments during a resize at the destination monitor's reported refresh rate. It uses 60 Hz if Windows does not report a rate. Windows controls the active window during a native title-bar drag or border resize.

```lua
return { easing = { 0.22, 1, 0.36, 1 }, animation_duration_ms = 240 }
```

For a scoped desktop test, repeat `--only-pid PID` for each disposable app process you want HyprWin to manage.

### Editor completion

Open the config folder in an editor with LuaLS or compatible EmmyLua annotation support. Fresh configs include `hyprwin.d.lua`. For an existing config, run this command from its folder:

```powershell
hyprwin generate-definitions --output hyprwin.d.lua
```

Add `---@type HyprWin.Config` immediately above the local table that your entry file returns. For individual modules, use types such as `HyprWin.Binding[]` and `HyprWin.StickyRule[]`.

Run `hyprwin generate-definitions` to print the file to stdout. The `--output` option writes UTF-8 and requires a new file path.

## Sticky bars

Windows AppBars reserve space through the shell. HyprWin uses the resulting per-monitor work area, including the Windows taskbar. A plugin that registers an AppBar needs no HyprWin configuration. [Windows AppBar API](https://learn.microsoft.com/en-us/windows/win32/shell/application-desktop-toolbars)

For a bar that uses an ordinary window, add a rule to your Lua config.

```lua
sticky_rules = {
    { exe = "statusbar.exe", class = "StatusBarWindow", edge = "top" },
},
```

Use `top`, `bottom`, `left`, or `right`. Executable and class names match without regard to case. Omit `class` to match every top-level window of that executable. The first matching rule determines the edge. Matching windows stay at their own placement across HyprWin workspaces.

The bar must touch the chosen edge and span the work area along that edge. HyprWin uses its visible bounds in screen pixels, then applies the configured outer gap to the remaining area. Adjacent bars can stack along an edge. Hiding, minimizing, moving away from the edge, or closing a bar releases its reservation. A bar that Windows already accounts for uses the same space once.

## Windows desktop stress test

Close your usual HyprWin instance and leave the mouse free on an unlocked Windows desktop with two monitors. The test starts its own HyprWin instance, opens disposable windows, and uses the pointer to verify edge drops and exercise title-bar drags, modifier drags, and resizing. A seeded sequence then moves, opens, hides, restores, and closes windows while switching workspaces.

```powershell
cargo test --locked --test desktop_fuzz -- --ignored --nocapture
```

On failure, the test prints the seed and a temporary folder with the action trace and HyprWin output. It restarts the test instance once and reports whether it responds. Set `HYPRWIN_FUZZ_SEED` and `HYPRWIN_FUZZ_STEPS` to the reported values to replay the sequence.

## License

HyprWin is available under the [MIT License](LICENSE).
