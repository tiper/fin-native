// THE CIRCULAR CUTOUT — prepended (`gfx::glsl_rcut!`) to the CUTOUT variants of the programs
// that draw the profile chip (`fs_src.frag`, `fs_img.frag`, `fs_shadow.frag`, `fs_glass.frag`),
// bound only while `gfx::rcut_set` holds a cutout.
// Exact inverse of `rclip.glsl`: keeps the OUTSIDE of the circle `u_cut_c.xy` with radius
// `u_cut_c.z`, weighted by strength `u_cut_c.w` (1.0 = full transparent hole, 0.0 = untouched).
//
// The coordinate is authored px from a vertex varying `v_cut_px` (never `gl_FragCoord`), and
// every cutout variant is its own program (`dither.glsl` cost rule 1): every plain program stays
// byte-identical to what shipped.
//
// Blend: straight-alpha default (`SRC_ALPHA, ONE_MINUS_SRC_ALPHA`), so coverage multiplies alpha
// only and leaves RGB untouched.
//
// Sits before the file's own `precision` statement, so every declaration names its precision.
varying highp vec2 v_cut_px;
uniform highp vec4 u_cut_c; // (centre.x, centre.y, radius, strength) in authored px
highp float rcut_cover(highp vec2 p) {
  highp float d = length(p - u_cut_c.xy) - u_cut_c.z;
  return 1.0 - u_cut_c.w * (1.0 - clamp(d + 0.5, 0.0, 1.0));
}
mediump vec4 rcut_out(mediump vec4 c) { return vec4(c.rgb, c.a * rcut_cover(v_cut_px)); }
