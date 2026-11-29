local constants = require("constants")

return {
    inner_gap = constants.gap,
    outer_gap = constants.gap,
    animation_duration_ms = 180,
    easing = "ease_out_cubic", -- Also accepts "linear", "ease_in_out_cubic", or four Bézier numbers.
}
