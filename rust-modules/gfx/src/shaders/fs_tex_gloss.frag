// Plain texture + affine gloss for the interior of a split focused card (`CardPath::Focus`),
// matching `fs_img.frag` `PLX_FOCUS`'s interior early-out without carrying its SDF, rim, glare or
// risen-shadow registers on Midgard. Pairs with `VS_FOCUS`.
precision mediump float;
varying highp vec2 v_cuv;
varying highp float v_gloss;
uniform sampler2D u_tex;
uniform vec4 u_tint;
uniform highp vec3 u_focus;
void main(){
  vec4 c = texture2D(u_tex, v_cuv);
  vec3 tex = c.rgb * u_tint.rgb;
  float ta = c.a * u_tint.a;
  if (u_focus.x > 0.0) {
    tex = mix(tex, vec3(1.0), clamp(1.0 - v_gloss / 0.34, 0.0, 1.0) * 0.14 * u_focus.x);
  }
  gl_FragColor = vec4(tex, ta);
}
