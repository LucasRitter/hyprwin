local constants = require("constants")

---@type HyprWin.Easing
local easing = "ease_out_cubic"

return {
    inner_gap = constants.gap,
    outer_gap = constants.gap,
    animation_duration_ms = 180,
    easing = easing,
}
