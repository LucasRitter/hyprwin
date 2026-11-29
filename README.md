<img src="assets/icon.svg" width="64" height="64" alt="">

# HyprWin

HyprWin is a Rust window manager for Windows inspired by Hyprland. It tiles resizable windows with binary space partitioning (BSP) and animates changes to their positions and sizes.

## Build and run

Install Rust for Windows and the Visual Studio C++ Build Tools with the Windows SDK. Build from the project directory, then start HyprWin as a regular user.

```powershell
cargo build --release --locked
.\target\release\hyprwin.exe
```

Use `Win+Ctrl+Q` or press `Ctrl+C` in the HyprWin console to quit and restore managed windows. Leave the console open while HyprWin runs.

HyprWin uses each monitor's Windows work area and leaves room for the taskbar. Its numbered workspaces operate within the current Windows desktop. Dialogs, fixed-size windows, and elevated apps stay under Windows control.

## System tray

Right-click the HyprWin icon in the Windows notification area. If needed, open the taskbar's hidden icons.

| Menu item | Action |
| --- | --- |
| Toggle Tiling | Release managed windows and reveal hidden workspaces. Select again to resume tiling. |
| Toggle Diagnostics | Show or hide live monitor, workspace, and window status. |
| Toggle Animations | Switch between animated transitions and immediate moves. |
| Exit | Quit HyprWin and restore managed windows. |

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

The floating and fullscreen shortcuts follow the CachyOS Hyprland defaults. Configured shortcuts take precedence over overlapping Windows shortcuts while HyprWin is running. Change bindings in Lua to keep a Windows shortcut. [CachyOS keybindings](https://github.com/CachyOS/wiki/blob/next/src/content/docs/configuration/desktop_environments/hyprland.mdx#keybinds)

## Lua configuration

Copy [examples/hyprwin.lua](examples/hyprwin.lua) to `~/.config/hyprwin/hyprwin.lua` (`%USERPROFILE%\.config\hyprwin\hyprwin.lua`). To use another file, start HyprWin with `--config PATH`. Restart HyprWin after changes.

Return one Lua table. Omit a setting to use its default. `layout = "bsp"` selects the initial layout. Set `animation_duration_ms = 0` for immediate moves. Use `float_rules` to list executable names that should start floating. If you supply `bindings`, provide the complete set of shortcuts you want.

Set `easing` to `"linear"`, `"ease_in_out_cubic"`, or `"ease_out_cubic"` (the default). For a custom cubic Bézier curve, supply four numbers in `{ x1, y1, x2, y2 }` order. Each number must be between 0 and 1.

```lua
return { easing = { 0.22, 1, 0.36, 1 }, animation_duration_ms = 240 }
```

For a scoped desktop test, repeat `--only-pid PID` for each disposable app process you want HyprWin to manage.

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
