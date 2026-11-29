-- HyprWin uses Lua 5.4. This file returns one configuration table.
local config = {
    layout = "bsp",
    inner_gap = 8,
    outer_gap = 8,
    animation_duration_ms = 180,
    easing = "ease_out_cubic", -- linear, ease_in_out_cubic, ease_out_cubic
    -- Replace easing with a custom cubic Bézier curve, such as { 0.22, 1, 0.36, 1 }.

    -- Reserve space for an external bar that does not register as a Windows AppBar.
    sticky_rules = {
        -- { exe = "statusbar.exe", class = "StatusBarWindow", edge = "top" },
    },

    -- Define bindings to replace the built-in bindings.
    bindings = {
        { modifiers = { "win", "alt" }, key = "space", action = "float" },
        { modifiers = { "win" }, key = "f", action = "fullscreen" },
        { modifiers = { "win", "ctrl" }, key = "q", action = "exit" },
        { modifiers = { "win", "alt" }, key = "left", action = "focus", direction = "left" },
        { modifiers = { "win", "alt" }, key = "right", action = "focus", direction = "right" },
        { modifiers = { "win", "alt" }, key = "up", action = "focus", direction = "up" },
        { modifiers = { "win", "alt" }, key = "down", action = "focus", direction = "down" },
        { modifiers = { "win", "alt", "shift" }, key = "left", action = "swap", direction = "left" },
        { modifiers = { "win", "alt", "shift" }, key = "right", action = "swap", direction = "right" },
        { modifiers = { "win", "alt", "shift" }, key = "up", action = "swap", direction = "up" },
        { modifiers = { "win", "alt", "shift" }, key = "down", action = "swap", direction = "down" },
    },

    -- Exact executable names; matching ignores case. Wildcards are not supported.
    float_rules = {}, -- For example: { "notepad.exe" }
}

for workspace = 1, 9 do
    local key = tostring(workspace)
    table.insert(config.bindings, {
        modifiers = { "win", "ctrl" }, key = key, action = "workspace", workspace = workspace,
    })
    table.insert(config.bindings, {
        modifiers = { "win", "ctrl", "shift" }, key = key,
        action = "move_to_workspace", workspace = workspace,
    })
end

return config
