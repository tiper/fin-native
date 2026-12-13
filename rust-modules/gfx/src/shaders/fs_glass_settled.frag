// Lean settled-frost glass composite: `fs_glass.frag` (PLX_FROST) with morph join (`u_mrg*`,
// `u_boff`), 5-tap `u_deep`, 4-corner `u_wash_*`, `u_source_alpha`, `u_clear` and `u_spec` (`pow`)
// compiled out. Bound by `draw_glass_frozen` when a frosted menu is at rest (not morphing, not
// clear, no specular lobe) so Midgard does not spill registers for unused branches.
precision mediump float;
varying highp vec2 v_cuv;
varying highp vec2 v_p;
uniform sampler2D u_tex;
uniform vec4 u_tint;
uniform highp float u_iradius;
uniform highp vec2 u_ch;
uniform highp vec2 u_uvpx;
uniform highp float u_bevel;
uniform highp float u_lens;
uniform vec4 u_edge;
uniform vec3 u_light;
uniform sampler2D u_sharp;
uniform vec4 u_sharp_rect;
uniform vec2 u_sharp_px;
uniform float u_sharpw;
uniform float u_rimw;
uniform vec4 u_scrim_top;
uniform vec4 u_scrim_bot;
uniform float u_rimclear;
uniform vec4 u_dim;
uniform highp vec4 u_dim_uv;
uniform float u_dim_field;
uniform sampler2D u_dim_tex;
uniform float u_dim_sharp;
uniform vec4 u_rimcol;
uniform vec4 u_rimlit;

vec3 dimRGB(vec3 c, highp vec2 uv, vec4 g){
  if (u_dim.a > 0.0) {
    vec3 ink = u_dim.rgb;
    float a = u_dim.a;
    if (u_dim_field > 1.5) {
      ink *= g.rgb;
      a *= g.a;
    } else if (u_dim_field > 0.0) {
      vec4 f = texture2D(u_dim_tex, uv * u_dim_uv.xy + u_dim_uv.zw);
      ink *= f.rgb;
      a *= f.a;
    }
    c = mix(c, ink, a);
  }
  return c;
}

highp float sdBox(highp vec2 p, highp vec2 b, highp float r){
  highp vec2 q = abs(p) - b + vec2(r);
  return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

highp vec2 sdBoxNormal(highp vec2 p, highp vec2 b, highp float r){
  highp vec2 s = sign(p);
  highp vec2 q = abs(p) - b + vec2(r);
  highp vec2 m = max(q, 0.0);
  if (m.x > 0.0 || m.y > 0.0) return s * normalize(m + vec2(1e-5));
  return s * (q.x > q.y ? vec2(1.0, 0.0) : vec2(0.0, 1.0));
}

void main(){
  highp float d = -u_bevel - 1.0;
  if (!all(lessThan(abs(v_p), u_ch - vec2(max(u_iradius, u_bevel) + 1.0)))) {
    d = sdBox(v_p, u_ch, u_iradius);
  }
  if (d < -u_bevel) {
    vec3 flat_rgb = texture2D(u_tex, v_cuv).rgb * u_tint.rgb;
    vec4 fsc = mix(u_scrim_top, u_scrim_bot, clamp(v_p.y / u_ch.y * 0.5 + 0.5, 0.0, 1.0));
    flat_rgb = mix(flat_rgb, fsc.rgb, fsc.a);
    gl_FragColor = vec4(plx_dither(flat_rgb), u_tint.a);
    return;
  }
  highp float t = clamp(1.0 + d / u_bevel, 0.0, 1.0);
  highp float lens = t * t;
  highp vec2 nrm = sdBoxNormal(v_p, u_ch, u_iradius);
  highp vec2 push = nrm * (lens * u_lens);
  highp vec2 buv = v_cuv + push * u_uvpx;
  vec4 g = texture2D(u_tex, buv);
  vec3 rgb = g.rgb;
  if (u_sharpw > 0.0) {
    highp vec2 f = v_p / (2.0 * u_ch) + 0.5;
    highp vec2 suv = u_sharp_rect.xy + f * u_sharp_rect.zw;
    vec3 sharp = texture2D(u_sharp, suv + push * u_sharp_px).rgb;
    if (u_dim_sharp > 0.0) sharp = dimRGB(sharp, buv, g);
    rgb = mix(rgb, sharp, smoothstep(0.0, 1.0, t) * u_sharpw);
  }
  rgb *= u_tint.rgb;
  float band = smoothstep(0.55, 1.0, t) * (1.0 - smoothstep(0.94, 1.0, t));
  float ndl = dot(nrm, u_light.xy);
  rgb += u_edge.rgb * (band * max(ndl, 0.0) * u_edge.a);
  rgb *= 1.0 + band * min(ndl, 0.0) * u_light.z;
  vec4 sc = mix(u_scrim_top, u_scrim_bot, clamp(v_p.y / u_ch.y * 0.5 + 0.5, 0.0, 1.0));
  rgb = mix(rgb, sc.rgb, sc.a * (1.0 - t * u_rimclear));
  float rimShape = smoothstep(-u_rimw - 0.75, -u_rimw + 0.75, d) * (1.0 - smoothstep(-0.5, 0.5, d));
  float rimw = clamp(rimShape * u_rimcol.a, 0.0, 1.0);
  rgb = mix(rgb, u_rimcol.rgb, rimw);
  float litw = clamp(rimShape * u_rimlit.a * max(-nrm.y, 0.0), 0.0, 1.0);
  rgb = mix(rgb, u_rimlit.rgb, litw);
  rimw = max(rimw, litw);
  float cov = 1.0 - smoothstep(-1.0, 1.0, d);
  gl_FragColor = vec4(plx_dither(rgb), max(u_tint.a * cov, clamp(rimw, 0.0, 1.0)));
}
