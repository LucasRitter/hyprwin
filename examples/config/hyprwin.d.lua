---@meta

---@alias HyprWin.Direction "left"|"right"|"up"|"down"
---@alias HyprWin.Edge "top"|"bottom"|"left"|"right"
---@alias HyprWin.Modifier "alt"|"ctrl"|"control"|"shift"|"win"|"windows"
---@alias HyprWin.Workspace integer Workspace number from 1 to 9.
---@alias HyprWin.Bezier number[] Four numbers from 0 to 1 in x1, y1, x2, y2 order.
---@alias HyprWin.Easing "linear"|"ease_in_out_cubic"|"ease_out_cubic"|HyprWin.Bezier

---@class HyprWin.Hotkey
---@field modifiers HyprWin.Modifier[] Names are case-insensitive. Use an empty array for no modifiers.
---@field key string Use one ASCII letter or digit, Space, an arrow name, or F1 through F12. Case is ignored.

---@class HyprWin.SimpleBinding: HyprWin.Hotkey
---@field action "float"|"fullscreen"|"exit"

---@class HyprWin.DirectionBinding: HyprWin.Hotkey
---@field action "focus"|"swap"
---@field direction HyprWin.Direction

---@class HyprWin.WorkspaceBinding: HyprWin.Hotkey
---@field action "workspace"|"move_to_workspace"
---@field workspace HyprWin.Workspace

---@alias HyprWin.Binding HyprWin.SimpleBinding|HyprWin.DirectionBinding|HyprWin.WorkspaceBinding

---@class HyprWin.StickyRule
---@field exe string Literal executable name, without a path or wildcards. Case is ignored.
---@field class? string Nonempty Windows class name. Omit to match all windows of the executable.
---@field edge HyprWin.Edge

---@class HyprWin.Config
---@field layout? "bsp" Defaults to bsp.
---@field inner_gap? integer Nonnegative gap between tiles in pixels. Defaults to 8.
---@field outer_gap? integer Nonnegative gap around the layout in pixels. Defaults to 8.
---@field animation_duration_ms? integer Duration from 0 to 10000 milliseconds. Use 0 for immediate moves. Defaults to 180.
---@field easing? HyprWin.Easing Defaults to ease_out_cubic.
---@field bindings? HyprWin.Binding[] Complete list of hotkeys. Provide at least one binding and use each key combination once.
---@field float_rules? string[] Literal executable names. Case is ignored.
---@field sticky_rules? HyprWin.StickyRule[] Check rules in order and use the first match.
