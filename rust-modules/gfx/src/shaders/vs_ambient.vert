// Four-corner field vertex shader (pairs with fs_ambient.frag): the same unit -> pixel rect mapping
// as vs_src.vert, drawn over static GL_TRIANGLE_STRIP grids (16×16, 4×12, 4×4, 1×12) or the unit
// quad via draw_scrim_mesh / draw_field_mesh rather than a single raw quad, and the WHOLE bilinear
// field `mix(mix(tl, tr, u), mix(bl, br, u), v)` evaluated here, per vertex.
//
// History, all measured on the television with the HWCNT vinstr profiler: the field was first three mixes
// per fragment (3.2M GPU cycles a frame for the hero's corner scrim alone, 2026-09-02); then the two
// horizontal mixes moved here as exact varyings over one quad, leaving one mix and three varyings
// per fragment. On the mesh a triangle's linear interpolation is within half an 8-bit code of the
// field (`gfx.rs`'s mesh test), so the fragment reads ONE varying and does no colour arithmetic:
// ~0.4M fewer cycles a frame for Home's full-screen wash (2026-09-19).
//
// THE GROUND SHADE (`PLX_SCRIM_EDGE` / `PLX_SCRIM_BLOCKS`, `gfx/scrim.rs`): either a continuous
// edge field (`PLX_SCRIM_EDGE`, 5 vec4s) or up to six soft rounded blocks of one ink
// (`PLX_SCRIM_BLOCKS`, 12 vec4s + live count `u_scn`), each evaluated HERE, per vertex, and stacked
// `1 - prod(1 - a_i)` into the ink alpha the wash already carries. It is the ramp's own move for a
// field no straight ramp describes, so the fragment still reads one varying and does no colour
// arithmetic. A block is a rounded rectangle's signed distance `sd` (centre and the half extents of
// the rectangle its corner arcs are centred on in the first vec4, the radius, 1/feather and peak in
// the second) and the alpha `peak * (1 - smoothstep(0, feather, sd))`; an unused block has peak 0
// and adds exactly nothing. The live blocks are the FIRST `u_scn` of the six (`GroundShade::live`),
// unrolled with constant array indices so Mali never spills `u_sc` to the stack: a ground with no
// blocks variant pays nothing, and a hero with three blocks runs three distances. A block past the
// count is a factor of exactly 1.0, so stopping changes no bit of the product.
attribute vec2 a_pos;
uniform vec4 u_rect;
uniform vec2 u_screen;
// One name per `uniform` / `varying` / `attribute` statement, here and in every shader. The four
// corners below were one `uniform vec4 a, b, c, d;` statement, the only multi-declarator in `shaders/`.
// The Samsung TV 10.0 emulator (YaGL over Mesa) rejected this program with that statement and compiles
// it with the split (measured there; a host test in `gfx.rs` keeps every such statement to one name).
// The uniforms are found by name, so a driver that reads either spelling sees the same program.
uniform vec4 u_atl;
uniform vec4 u_atr;
uniform vec4 u_abr;
uniform vec4 u_abl;
varying vec4 v_col;
#ifdef PLX_DITHER_NC
// The dither tile's coordinate (`shaders/dither.glsl`, cost rule 4): target px / NOISE_DIM, linear
// in position, so interpolated exactly and never computed per fragment. Only the programs whose
// vertex source is built with `gfx::glsl_vs_dithered!` carry it.
varying highp vec2 v_dither_nc;
#endif
#ifdef PLX_WASH_INK
// THE INK RAMP ON THE WASH (`gfx::draw_ambient_inked`): a vertical scrim ramp of one ink laid over
// the field — the screen's atmospheric ramp, which used to be one or two more full-width blended
// passes over the same pixels. Its alpha runs LINEARLY from `u_inka.x` at this rect's top to
// `u_inka.y` at its bottom (the caller cuts the ramp at its knees, so each rect is one straight
// segment), which makes it exact per vertex, like the field itself.
#ifndef PLX_ART_WASH
uniform vec3 u_ink;
#endif
uniform vec2 u_inka;
#endif
#ifdef PLX_SCRIM_EDGE
// An edge field packs its side shade, three shelf stops, a soft join and a top fade; `scrim::SideShade`
// and `scrim::EdgeShade::at` are the same arithmetic. The side is a box (u_sc[0] = horizontal and
// vertical easing), or, when u_sc[4].z is 1, an ellipse about the corner u_sc[4].xy (u_sc[0] =
// 1/reach semi-axes and min(reach)/feather). When u_sc[4].z is 2 the whole field is the hero's
// bottom fade and radial vignette, packed by `scrim::SideShade::Vignette`: u_sc[0] = (screen.w,
// screen.h, the bottom fade's reach, its gain), u_sc[1] = (radial centre.xy, its reach, its gain),
// u_sc[2] = (the radial smoothstep's two edges, the field's vertical origin, the bottom curve mix
// from linear to quartic), u_sc[3] = (the top fade's mix from and to, its smoothstep's two edges),
// u_sc[4] = (optional top-band start, end, 2.0, peak). The vertical origin is subtracted before
// the screen fraction, so a translated draw's field lands where the authored one does. The
// arithmetic is `EdgeShade::at`'s, term for term.
uniform vec4 u_sc[5];
float scrim_alpha(vec2 px) {
  if (u_sc[4].z > 1.5) {
    vec4 frame = u_sc[0];
    vec2 scr = max(frame.xy, vec2(1.0));
    float v = clamp((px.y - u_sc[2].z) / scr.y, 0.0, 1.0);
    float bottom_t = clamp((1.0 - v) / frame.z, 0.0, 1.0);
    float bt2 = bottom_t * bottom_t;
    float bottom = (1.0 - mix(bottom_t, bt2 * bt2, u_sc[2].w)) * frame.w;
    vec4 radial_p = u_sc[1];
    float r_norm = length(px - radial_p.xy) / radial_p.z;
    float top = mix(u_sc[3].x, u_sc[3].y, smoothstep(u_sc[3].z, u_sc[3].w, v));
    float radial = smoothstep(u_sc[2].x, u_sc[2].y, r_norm) * radial_p.w * top;
    float vig = 1.0 - (1.0 - bottom) * (1.0 - radial);
    if (u_sc[4].w > 0.0) {
      float tf = u_sc[4].w * (1.0 - smoothstep(u_sc[4].x, u_sc[4].y, px.y));
      vig = 1.0 - (1.0 - vig) * (1.0 - tf);
    }
    return clamp(vig, 0.0, 1.0);
  }
  vec4 edge = u_sc[0];
  vec4 shelf = u_sc[1];
  vec4 ink = u_sc[2];
  float upper;
  if (u_sc[4].z > 0.5) {
    vec2 q = vec2(px.x - u_sc[4].x, u_sc[4].y - px.y);
    float t = clamp((1.0 - length(q * edge.xy)) * edge.z, 0.0, 1.0);
    upper = ink.z * t * t * (3.0 - 2.0 * t);
  } else {
    upper = ink.z * (1.0 - smoothstep(edge.x, edge.y, px.x)) * smoothstep(edge.z, edge.w, px.y);
  }
  vec3 top = u_sc[3].xyz;
  if (top.z > 0.0) upper += top.z * (1.0 - smoothstep(top.x, top.y, px.y));
  float foot = px.y < shelf.y
    ? mix(shelf.w, ink.x, clamp((px.y - shelf.x) / (shelf.y - shelf.x), 0.0, 1.0))
    : mix(ink.x, ink.y, clamp((px.y - shelf.y) / (shelf.z - shelf.y), 0.0, 1.0));
  float blend = max(0.0, ink.w - abs(upper - foot));
  return min(upper + foot, max(upper, foot) + blend * blend * 0.25 / ink.w);
}
#endif
#ifdef PLX_SCRIM_BLOCKS
// Six blocks, two vec4 each: (cx, cy, hx - r, hy - r) and (r, 1/feather, peak, 0), in device pixels.
uniform vec4 u_sc[12];
// How many of them are live, from the first: 0 for no shade at all.
uniform float u_scn;
float shade_block(vec4 f, vec4 sh, vec2 px) {
  vec2 d = max(abs(px - f.xy) - f.zw, 0.0);
  float t = clamp((length(d) - sh.x) * sh.y, 0.0, 1.0);
  return sh.z * (1.0 - t * t * (3.0 - 2.0 * t));
}
float scrim_alpha(vec2 px) {
  float keep = 1.0;
  if (u_scn > 0.0) keep *= 1.0 - shade_block(u_sc[0], u_sc[1], px);
  if (u_scn > 1.0) keep *= 1.0 - shade_block(u_sc[2], u_sc[3], px);
  if (u_scn > 2.0) keep *= 1.0 - shade_block(u_sc[4], u_sc[5], px);
  if (u_scn > 3.0) keep *= 1.0 - shade_block(u_sc[6], u_sc[7], px);
  if (u_scn > 4.0) keep *= 1.0 - shade_block(u_sc[8], u_sc[9], px);
  if (u_scn > 5.0) keep *= 1.0 - shade_block(u_sc[10], u_sc[11], px);
  return 1.0 - keep;
}
#endif
#ifdef PLX_SCRIM_LAYER
// The scrim drawn ALONE over what is under it (the layered frames: a hero slide's two art layers):
// the ink and its stacked alpha, as the colour the plain program blends.
uniform vec3 u_ink;
#endif
#ifdef PLX_ART_WASH
// The ramp goes OVER the art, so the art-wash fragment applies it: hand it the alpha.
varying float v_inka;
// The wash with a photograph dissolved INTO it (`fs_art_wash.frag`, `gfx::draw_art_wash`): the
// same field over static GL_TRIANGLE_STRIP grids (16×16, 4×12, 4×4, 1×12) via draw_scrim_mesh,
// also handing the fragment the photograph's texture coordinate.
// It is linear in position, so — like the noise coordinate — it interpolates exactly and the
// fragment does no arithmetic to find it.
uniform highp vec4 u_art;    // the art quad: (x, y, 1/w, 1/h) in authored pixels
uniform highp vec4 u_uvrect; // the texture window the quad samples: (u, v, du, dv)
varying highp vec2 v_cuv;
#endif
void main(){
  vec2 px = u_rect.xy + a_pos * u_rect.zw;
#ifdef PLX_SCRIM_LAYER
  v_col = vec4(u_ink, scrim_alpha(px));
#else
  v_col = mix(mix(u_atl, u_atr, a_pos.x), mix(u_abl, u_abr, a_pos.x), a_pos.y);
#endif
#ifdef PLX_DITHER_NC
  v_dither_nc = px * (1.0 / 256.0);
#endif
#ifdef PLX_WASH_INK
  float inka = mix(u_inka.x, u_inka.y, a_pos.y);
#if defined(PLX_SCRIM_EDGE) || defined(PLX_SCRIM_BLOCKS)
  inka = mix(inka, 1.0, scrim_alpha(px));
#endif
#ifdef PLX_ART_WASH
  v_inka = inka;
#else
  v_col.rgb = mix(v_col.rgb, u_ink, inka);
#endif
#endif
#ifdef PLX_ART_WASH
  v_cuv = u_uvrect.xy + (px - u_art.xy) * u_art.zw * u_uvrect.zw;
#endif
  vec2 ndc = px / u_screen * 2.0 - 1.0;
  gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);
}
