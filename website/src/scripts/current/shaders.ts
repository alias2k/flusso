/**
 * The fluid, as WebGL2 shaders. Positions are CSS pixels of the viewport with y growing downwards, and velocities are
 * pixels per second relative to the page, so an eddy stays with the paragraph it formed beside while the page scrolls.
 */
import { SAMPLES } from "./route.ts";

/** Waves the shaders follow at once; `fluid.ts` drops the oldest past this. */
export const WAVES = 6;

const HEAD = `#version 300 es
precision highp float;
precision highp int;
precision highp sampler2D;
`;

const ROUTE = `
uniform sampler2D u_route;
uniform float u_scroll;
uniform vec3 u_tables[3];
uniform vec3 u_water;
uniform float u_front;
uniform float u_gate;
uniform float u_heroEnd;
uniform vec3 u_closed;
uniform float u_strands;
vec4 along(float strand, float u) {
  float x = clamp(u, 0.0, 1.0) * ${(SAMPLES - 1).toFixed(1)};
  int i = int(x);
  vec4 a = texelFetch(u_route, ivec2(i, int(strand)), 0);
  vec4 b = texelFetch(u_route, ivec2(min(i + 1, ${SAMPLES - 1}), int(strand)), 0);
  vec4 p = mix(a, b, x - float(i));
  p.y -= u_scroll;
  return p;
}
vec3 colourAt(float strand, float become) {
  int table = int(strand / (u_strands / 3.0));
  return mix(u_tables[table], u_water, become * (mod(strand, 5.0) < 1.0 ? 0.55 : 1.0));
}
float closedAt(float strand) {
  int sink = int(mod(strand, 3.0));
  return sink == 0 ? u_closed.x : sink == 1 ? u_closed.y : u_closed.z;
}
/** 1 where fluid runs, 0 where the front hasn't come yet or a stopped sink holds it back. */
float wet(float strand, float u) {
  float dry = closedAt(strand) * step(u_gate, u) * step(u, u_heroEnd);
  return smoothstep(u_front + 0.001, u_front - 0.006, u) * (1.0 - dry);
}
`;

const NOISE = `
float hash(float n) { return fract(sin(n * 91.3458) * 47453.5453); }
float noise(float x) { float i = floor(x), f = fract(x); return mix(hash(i), hash(i + 1.0), f * f * (3.0 - 2.0 * f)); }
`;

/** Turbulence without sources or drains: the curl of smooth noise, in page coordinates, slowly changing. */
const TURBULENCE = `
float cell(vec3 p) { p = fract(p * vec3(0.1031, 0.1030, 0.0973)); p += dot(p, p.yxz + 33.33); return fract((p.x + p.y) * p.z); }
float field(vec3 p) {
  vec3 i = floor(p), f = fract(p);
  f = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
  vec4 near = vec4(cell(i), cell(i + vec3(1, 0, 0)), cell(i + vec3(0, 1, 0)), cell(i + vec3(1, 1, 0)));
  vec4 far = vec4(cell(i + vec3(0, 0, 1)), cell(i + vec3(1, 0, 1)), cell(i + vec3(0, 1, 1)), cell(i + vec3(1, 1, 1)));
  vec4 now = mix(near, far, f.z);
  return mix(mix(now.x, now.y, f.x), mix(now.z, now.w, f.x), f.y);
}
vec2 swirl(vec2 at, float size, float time) {
  vec3 p = vec3(at / size, time);
  float e = 0.12, c = field(p);
  return vec2(field(p + vec3(0.0, e, 0.0)) - c, c - field(p + vec3(e, 0.0, 0.0))) / e;
}
/** The coarse flow read through a smooth curve: plain filtering shows its cells as creases in the fluid. */
vec4 smoothly(sampler2D field, vec2 uv) {
  vec2 size = vec2(textureSize(field, 0)), p = uv * size - 0.5, i = floor(p), f = p - i;
  vec2 w0 = (1.0 - f) * (1.0 - f) * (1.0 - f) / 6.0, w1 = (4.0 - 6.0 * f * f + 3.0 * f * f * f) / 6.0;
  vec2 w3 = f * f * f / 6.0, w2 = 1.0 - w0 - w1 - w3;
  vec2 g0 = w0 + w1, g1 = w2 + w3;
  vec2 a = (i - 0.5 + w1 / g0) / size, b = (i + 1.5 + w3 / g1) / size;
  return (texture(field, a) * g0.x + texture(field, vec2(b.x, a.y)) * g1.x) * g0.y
    + (texture(field, vec2(a.x, b.y)) * g0.x + texture(field, b) * g1.x) * g1.y;
}
`;

export const FULL = `${HEAD}
out vec2 v_uv;
uniform float u_flip;
void main() {
  v_uv = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
  gl_Position = vec4(v_uv.x * 2.0 - 1.0, (v_uv.y * 2.0 - 1.0) * u_flip, 0.0, 1.0);
}`;

/** Carries a field along with the fluid, and with the page as it scrolls. */
export const ADVECT = `${HEAD}
in vec2 v_uv;
out vec4 o;
uniform sampler2D u_velocity, u_field;
uniform vec2 u_size;
uniform float u_dt, u_shift, u_keep;
void main() {
  vec2 here = v_uv + vec2(0.0, u_shift / u_size.y);
  vec2 from = here - u_dt * texture(u_velocity, here).xy / u_size;
  vec2 inside = step(vec2(0.0), from) * step(from, vec2(1.0));
  o = texture(u_field, from) * u_keep * inside.x * inside.y;
}`;

/** Carries the fluid itself, with the fine turbulence the coarse flow is too coarse to hold. */
export const DRIFT = `${HEAD}${TURBULENCE}
in vec2 v_uv;
out vec4 o;
uniform sampler2D u_velocity, u_field;
uniform vec2 u_size;
uniform float u_dt, u_shift, u_keep, u_scroll, u_time;
void main() {
  vec2 here = v_uv + vec2(0.0, u_shift / u_size.y);
  vec2 v = smoothly(u_velocity, here).xy;
  vec2 page = v_uv * u_size + vec2(0.0, u_scroll);
  float rough = 9.0 + min(length(v), 420.0) * 0.09;
  v += swirl(page, 58.0, u_time * 0.55) * rough + swirl(page + 91.0, 23.0, u_time * 0.9) * rough * 0.75
    + swirl(page + 17.0, 9.5, u_time * 1.3) * rough * 0.42;
  vec2 from = here - u_dt * v / u_size;
  vec2 inside = step(vec2(0.0), from) * step(from, vec2(1.0));
  vec4 ink = texture(u_field, from) * inside.x * inside.y;
  o = ink * u_keep;
}`;

/** The stream as wide soft ribbons: which way it wants to run (guide), or its colour (ink). */
export const RIBBON = `${HEAD}${ROUTE}
out float v_side;
out vec2 v_heading;
out vec3 v_colour;
out float v_u, v_wet, v_strand;
uniform vec2 u_size, u_span;
uniform float u_width, u_every;
uniform int u_steps;
void main() {
  float strand = min(float(gl_InstanceID) * u_every, u_strands - 1.0);
  float u = mix(u_span.x, u_span.y, float(gl_VertexID >> 1) / float(u_steps - 1));
  v_side = float(gl_VertexID & 1) * 2.0 - 1.0;
  vec4 p = along(strand, u);
  vec2 ahead = along(strand, u + 0.0015).xy - along(strand, u - 0.0015).xy;
  v_heading = ahead / max(length(ahead), 0.001);
  v_colour = colourAt(strand, p.z);
  v_u = u;
  v_wet = wet(strand, u);
  v_strand = strand;
  vec2 at = p.xy + vec2(-v_heading.y, v_heading.x) * v_side * u_width;
  gl_Position = vec4(at / u_size * 2.0 - 1.0, 0.0, 1.0);
}`;

export const GUIDE = `${HEAD}
in float v_side, v_wet;
in vec2 v_heading;
out vec4 o;
uniform float u_speed;
void main() {
  float weight = (1.0 - v_side * v_side) * 0.6;
  o = vec4(v_heading * u_speed * v_wet * weight, v_wet * weight, weight);
}`;

export const INK = `${HEAD}${NOISE}
in float v_side, v_u, v_wet, v_strand;
in vec3 v_colour;
out vec4 o;
uniform float u_time, u_rate, u_front;
void main() {
  float puff = noise(v_u * 210.0 - u_time * 2.9 + v_strand * 13.7) * noise(v_u * 80.0 - u_time * 1.2 + floor(v_strand / 3.0) * 3.1);
  float head = exp(-max(u_front - v_u, 0.0) * 130.0);
  float edge = (1.0 - v_side * v_side) * (1.0 - v_side * v_side);
  float a = edge * v_wet * u_rate * (smoothstep(0.16, 0.6, puff) * 3.4 + head * 0.8 + 0.03);
  o = vec4(v_colour * a, a);
}`;

/** Everything that pushes: the stream's own run, the pointer, waves from presses, scrolling, and solid things. */
export const FORCE = `${HEAD}${TURBULENCE}
in vec2 v_uv;
out vec4 o;
uniform sampler2D u_velocity, u_guide, u_solid, u_curl, u_ink;
uniform vec2 u_size, u_texel;
uniform float u_dt, u_slosh, u_time, u_scroll;
uniform vec4 u_pointer, u_waves[${WAVES}];
uniform float u_ages[${WAVES}];
void main() {
  vec2 at = v_uv * u_size;
  vec2 v = texture(u_velocity, v_uv).xy;

  float l = texture(u_curl, v_uv - vec2(u_texel.x, 0.0)).x, r = texture(u_curl, v_uv + vec2(u_texel.x, 0.0)).x;
  float t = texture(u_curl, v_uv - vec2(0.0, u_texel.y)).x, b = texture(u_curl, v_uv + vec2(0.0, u_texel.y)).x;
  float c = texture(u_curl, v_uv).x;
  vec2 ridge = vec2(abs(r) - abs(l), abs(b) - abs(t));
  ridge /= length(ridge) + 0.0001;
  v += vec2(ridge.y, -ridge.x) * c * 11.0 * u_dt;

  vec4 guide = texture(u_guide, v_uv);
  float held = min(guide.w, 1.0);
  vec2 wanted = guide.xy / max(guide.w, 0.001);
  v = mix(v, wanted, (1.0 - exp(-u_dt * 4.2)) * held);
  v.y += u_slosh * held * (0.7 + 0.6 * sin(at.x * 0.021 + u_time * 1.7));

  // A current is never even: broad slow eddies push it about where there is something to push.
  float thick = min(texture(u_ink, v_uv).a, 1.0);
  vec2 page = at + vec2(0.0, u_scroll);
  vec2 billow = swirl(page, 210.0, u_time * 0.32) * 240.0 + swirl(page + 47.0, 92.0, u_time * 0.5) * 300.0;
  v += billow * (0.25 + thick) * smoothstep(0.0, 0.12, thick) * (1.0 - held * 0.45) * u_dt;

  vec2 d = at - u_pointer.xy;
  v += u_pointer.zw * exp(-dot(d, d) / 5200.0);

  for (int i = 0; i < ${WAVES}; i++) {
    vec4 wave = u_waves[i];
    if (wave.z <= 0.0) continue;
    vec2 away = at - wave.xy;
    float far = length(away), rim = far - 60.0 - u_ages[i] * 520.0;
    v += away / max(far, 1.0) * wave.z * 2600.0 * u_dt * exp(-rim * rim / 3600.0) * exp(-u_ages[i] * 3.2);
  }

  float solid = texture(u_solid, v_uv).x;
  v *= 1.0 - solid * (1.0 - exp(-u_dt * 26.0));
  float speed = length(v);
  o = vec4(v * min(1.0, 2600.0 / max(speed, 1.0)), 0.0, 1.0);
}`;

export const CURL = `${HEAD}
in vec2 v_uv;
out vec4 o;
uniform sampler2D u_velocity;
uniform vec2 u_texel;
void main() {
  float l = texture(u_velocity, v_uv - vec2(u_texel.x, 0.0)).y, r = texture(u_velocity, v_uv + vec2(u_texel.x, 0.0)).y;
  float t = texture(u_velocity, v_uv - vec2(0.0, u_texel.y)).x, b = texture(u_velocity, v_uv + vec2(0.0, u_texel.y)).x;
  o = vec4(0.5 * (r - l - b + t), 0.0, 0.0, 1.0);
}`;

export const DIVERGENCE = `${HEAD}
in vec2 v_uv;
out vec4 o;
uniform sampler2D u_velocity;
uniform vec2 u_texel;
void main() {
  float l = texture(u_velocity, v_uv - vec2(u_texel.x, 0.0)).x, r = texture(u_velocity, v_uv + vec2(u_texel.x, 0.0)).x;
  float t = texture(u_velocity, v_uv - vec2(0.0, u_texel.y)).y, b = texture(u_velocity, v_uv + vec2(0.0, u_texel.y)).y;
  o = vec4(0.5 * (r - l + b - t), 0.0, 0.0, 1.0);
}`;

export const PRESSURE = `${HEAD}
in vec2 v_uv;
out vec4 o;
uniform sampler2D u_pressure, u_divergence;
uniform vec2 u_texel;
void main() {
  float l = texture(u_pressure, v_uv - vec2(u_texel.x, 0.0)).x, r = texture(u_pressure, v_uv + vec2(u_texel.x, 0.0)).x;
  float t = texture(u_pressure, v_uv - vec2(0.0, u_texel.y)).x, b = texture(u_pressure, v_uv + vec2(0.0, u_texel.y)).x;
  o = vec4((l + r + t + b - texture(u_divergence, v_uv).x) * 0.25, 0.0, 0.0, 1.0);
}`;

/** Air this slow can't be squeezed: taking the pressure's slope out is what makes it part around a panel and curl behind it. */
export const PROJECT = `${HEAD}
in vec2 v_uv;
out vec4 o;
uniform sampler2D u_pressure, u_velocity;
uniform vec2 u_texel;
void main() {
  float l = texture(u_pressure, v_uv - vec2(u_texel.x, 0.0)).x, r = texture(u_pressure, v_uv + vec2(u_texel.x, 0.0)).x;
  float t = texture(u_pressure, v_uv - vec2(0.0, u_texel.y)).x, b = texture(u_pressure, v_uv + vec2(0.0, u_texel.y)).x;
  o = vec4(texture(u_velocity, v_uv).xy - 0.5 * vec2(r - l, b - t), 0.0, 1.0);
}`;

/** How far the fluid has pushed each strand off its line. A strand springs back when the push ends. */
export const STRETCH = `${HEAD}
in vec2 v_uv;
out vec4 o;
uniform sampler2D u_field, u_velocity, u_guide;
uniform vec2 u_size;
uniform float u_dt, u_shift;
void main() {
  vec2 here = v_uv + vec2(0.0, u_shift / u_size.y);
  vec4 was = texture(u_field, here);
  vec4 guide = texture(u_guide, v_uv);
  vec2 push = texture(u_velocity, v_uv).xy - guide.xy / max(guide.w, 0.001) * min(guide.w * 4.0, 1.0);
  vec2 speed = was.zw + (push * 7.0 - was.xy * 70.0 - was.zw * 7.0) * u_dt;
  vec2 off = was.xy + speed * u_dt;
  o = vec4(clamp(off, -90.0, 90.0), clamp(speed, -1500.0, 1500.0));
}`;

export const SOLID_BOX = `${HEAD}
layout(location = 0) in vec4 a_box;
layout(location = 1) in float a_hard;
out vec2 v_at;
flat out vec2 v_half;
flat out float v_hard;
uniform vec2 u_size;
uniform float u_scroll;
void main() {
  vec2 corner = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1)) * 2.0 - 1.0;
  v_half = a_box.zw * 0.5;
  v_at = corner * (v_half + 58.0);
  v_hard = a_hard;
  vec2 at = a_box.xy + v_half + v_at - vec2(0.0, u_scroll);
  gl_Position = vec4(at / u_size * 2.0 - 1.0, 0.0, 1.0);
}`;

export const SOLID = `${HEAD}
in vec2 v_at;
flat in vec2 v_half;
flat in float v_hard;
out vec4 o;
void main() {
  vec2 out_ = max(abs(v_at) - v_half, 0.0);
  o = vec4(smoothstep(58.0, 0.0, length(out_)) * v_hard);
}`;

/** One step of a packet: it rides its strand, the fluid carries it off, and a spring brings it back. */
export const PACKET_STEP = `${HEAD}${ROUTE}${NOISE}
layout(location = 0) in vec4 a_motion;
layout(location = 1) in vec4 a_ride;
out vec4 v_motion;
out vec4 v_ride;
uniform sampler2D u_velocity;
uniform vec2 u_size, u_span;
uniform float u_dt, u_time, u_shift, u_length, u_speed, u_queue, u_rush;
uniform vec3 u_filled;
void main() {
  float u = a_ride.x, strand = a_ride.y, age = a_ride.z + u_dt, seed = a_ride.w;
  vec2 at = a_motion.xy - vec2(0.0, u_shift), v = a_motion.zw;
  float closed = closedAt(strand);
  int sink = int(mod(strand, 3.0));
  float filled = sink == 0 ? u_filled.x : sink == 1 ? u_filled.y : u_filled.z;
  float rest = u_gate - seed * u_queue * filled;
  bool waits = closed > 0.5 && u <= u_gate + 0.002 && u >= rest;
  float life = 3.0 + seed * 7.0;

  if (u > u_span.y || u < u_span.x || age > life) {
    float pick = hash(seed * 7.13 + u_time * 1.37 + float(gl_VertexID) * 0.0131);
    u = mix(u_span.x, u_span.y, pick);
    if (closed > 0.5 && u > u_gate && u < u_heroEnd) u = u_gate - seed * u_queue * filled;
    seed = hash(seed * 3.7 + pick);
    age = 0.0;
    at = along(strand, u).xy;
    v = vec2(0.0);
  }
  // What reaches the front has been delivered, and the next change comes in at the top.
  if (u > u_front && age > 0.05) {
    u = u_span.x + hash(seed * 5.1 + u_time) * 0.004;
    seed = hash(seed * 2.9 + u_time * 0.77);
    age = 0.0;
    at = along(strand, u).xy;
    v = vec2(0.0);
  }
  // Ahead of the front a packet waits unseen where it is, so the stream is as dense at its front as behind it.
  bool early = u > u_front;
  if (early) {
    age = 0.0;
    at = along(strand, u).xy;
    v = vec2(0.0);
  }

  vec4 p = along(strand, u);
  vec2 ahead = along(strand, u + 0.001).xy - along(strand, u - 0.001).xy;
  vec2 heading = ahead / max(length(ahead), 0.001);
  float pace = u_speed * (0.55 + 0.9 * seed);
  if (!waits && closed < 0.5 && u > u_gate - u_queue && u < u_heroEnd) pace *= 1.0 + u_rush * 3.5;
  if (waits || early) pace = 0.0;
  u += pace * u_dt / u_length;

  float head = exp(-max(u_front - u, 0.0) * 260.0);
  float side = sin(age * (2.0 + 3.0 * seed) + seed * 40.0);
  vec2 target = p.xy + vec2(-heading.y, heading.x) * side * (3.0 + 34.0 * head * seed);
  vec2 uv = clamp(at / u_size, 0.0, 1.0);
  vec2 air = texture(u_velocity, uv).xy;
  vec2 pull = (target - at) * (waits ? 60.0 : 22.0) - (v - heading * pace) * 5.0 + (air - v) * 6.5;
  v += pull * min(u_dt, 0.033);
  at += v * u_dt;
  v_motion = vec4(at, v);
  v_ride = vec4(u, strand, age, seed);
  gl_Position = vec4(0.0);
}`;

export const NOTHING = `${HEAD}
out vec4 o;
void main() { o = vec4(0.0); }`;

/** A packet, drawn out along its way as it speeds up. */
export const PACKET = `${HEAD}${ROUTE}
layout(location = 0) in vec4 a_motion;
layout(location = 1) in vec4 a_ride;
out vec2 v_at;
flat out vec2 v_half;
flat out vec4 v_colour;
uniform sampler2D u_solid;
uniform vec2 u_size;
uniform float u_glow, u_alpha;
void main() {
  vec2 corner = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1)) * 2.0 - 1.0;
  float speed = length(a_motion.zw);
  vec2 heading = speed > 1.0 ? a_motion.zw / speed : vec2(1.0, 0.0);
  float seed = a_ride.w;
  float thick = mix(0.35, 1.25, seed * seed * seed);
  v_half = vec2(clamp(speed * 0.013 * (0.5 + seed), thick, 16.0), thick);
  float halo = 1.5 + u_glow * 5.0;
  v_at = corner * (v_half + halo);
  vec2 at = a_motion.xy + heading * v_at.x + vec2(-heading.y, heading.x) * v_at.y;
  float solid = texture(u_solid, clamp(a_motion.xy / u_size, 0.0, 1.0)).x;
  float become = along(a_ride.y, a_ride.x).z;
  float alpha = smoothstep(0.0, 0.5, a_ride.z) * smoothstep(0.0, 0.8, 3.0 + seed * 7.0 - a_ride.z) * u_alpha * mix(0.25, 1.0, seed * seed) * (1.0 - solid * 0.8);
  v_colour = vec4(colourAt(a_ride.y, become), alpha);
  gl_Position = vec4(at.x / u_size.x * 2.0 - 1.0, 1.0 - at.y / u_size.y * 2.0, 0.0, 1.0);
}`;

export const PACKET_INK = `${HEAD}
in vec2 v_at;
flat in vec2 v_half;
flat in vec4 v_colour;
out vec4 o;
uniform float u_glow;
void main() {
  float d = length(vec2(max(abs(v_at.x) - v_half.x + v_half.y, 0.0), v_at.y)) - v_half.y;
  float body = smoothstep(0.6, -0.5, d);
  float halo = exp(-max(d, 0.0) * 0.7) * 0.3 * u_glow;
  float tail = mix(0.35, 1.0, smoothstep(-v_half.x, v_half.x, v_at.x));
  vec3 c = mix(v_colour.rgb, vec3(1.0), body * u_glow * 0.38);
  float a = max(body, halo) * v_colour.a * tail;
  o = vec4(c * a, a * (1.0 - 0.5 * u_glow));
}`;

/** A strand as a ribbon with soft edges: WebGL's own lines are one hard-edged dot wide, and show every step. */
export const STRAND = `${HEAD}${ROUTE}${TURBULENCE}
out vec4 v_colour;
out float v_off;
uniform sampler2D u_stretch, u_solid;
uniform vec2 u_size, u_span;
uniform float u_line, u_every, u_dot;
uniform int u_steps;
vec2 place(float strand, float u) {
  vec2 p = along(strand, u).xy;
  return p + smoothly(u_stretch, clamp(p / u_size, 0.0, 1.0)).xy;
}
void main() {
  float strand = min(float(gl_InstanceID) * u_every, u_strands - 1.0);
  float step_ = (u_span.y - u_span.x) / float(u_steps - 1);
  float u = u_span.x + float(gl_VertexID >> 1) * step_;
  vec2 at = place(strand, u), ahead = place(strand, u + step_) - place(strand, u - step_);
  vec2 across = vec2(-ahead.y, ahead.x) / max(length(ahead), 0.001);
  float half_ = 0.55 + u_dot;
  v_off = (float(gl_VertexID & 1) * 2.0 - 1.0) * half_;
  vec4 p = along(strand, u);
  float solid = texture(u_solid, clamp(at / u_size, 0.0, 1.0)).x;
  float ran = smoothstep(u_front + 0.001, u_front - 0.004, u);
  float dry = closedAt(strand) * step(u_gate, u) * step(u, u_heroEnd);
  v_colour = vec4(colourAt(strand, p.z), u_line * ran * (1.0 - solid * 0.9) * (1.0 - 0.6 * dry));
  at += across * v_off;
  gl_Position = vec4(at.x / u_size.x * 2.0 - 1.0, 1.0 - at.y / u_size.y * 2.0, 0.0, 1.0);
}`;

export const STRAND_INK = `${HEAD}
in vec4 v_colour;
in float v_off;
out vec4 o;
uniform float u_dot;
void main() {
  float a = v_colour.a * smoothstep(0.55 + u_dot, 0.55 - u_dot, abs(v_off));
  o = vec4(v_colour.rgb * a, a);
}`;

/** The ink as a liquid with a surface: lit by its own slope, glossy on the crests, deeper in colour where it is thick. */
export const SURFACE = `${HEAD}${TURBULENCE}
in vec2 v_uv;
out vec4 o;
uniform sampler2D u_ink, u_solid;
uniform vec2 u_size;
uniform vec3 u_colours[${WAVES}];
uniform vec4 u_waves[${WAVES}];
uniform float u_ages[${WAVES}], u_body, u_glow;
float height(vec2 uv) { return 1.0 - exp(-1.5 * smoothly(u_ink, uv).a); }
void main() {
  vec2 at = v_uv * u_size;
  vec4 ink = smoothly(u_ink, v_uv);
  float solid = texture(u_solid, v_uv).x;
  float clear = 1.0 - solid * 0.8;

  vec2 dx = vec2(2.2, 0.0) / u_size, dy = vec2(0.0, 2.2) / u_size;
  float h = 1.0 - exp(-1.5 * ink.a);
  vec2 slope = vec2(height(v_uv + dx) - height(v_uv - dx), height(v_uv + dy) - height(v_uv - dy));
  vec3 normal = normalize(vec3(-slope * 6.5, 1.0));
  vec3 light = normalize(vec3(-0.5, -0.72, 0.62));
  float facing = dot(normal, light);
  float gloss = pow(max(dot(normal, normalize(light + vec3(0.0, 0.0, 1.0))), 0.0), 70.0);
  float edge = pow(1.0 - normal.z, 1.5);

  vec3 c = ink.rgb / max(ink.a, 0.0005);
  vec3 deep = c * mix(0.86, 0.5, u_glow * h);
  vec3 shade = deep * (0.72 + 0.5 * facing) + c * edge * (0.35 + 0.9 * u_glow) + gloss * smoothstep(0.1, 0.5, h) * mix(0.3, 0.42, u_glow);
  float body = smoothstep(0.02, 0.3, h) * mix(0.3, 1.0, h) * u_body * clear;
  o = vec4(min(shade, 1.0) * body, body);

  for (int i = 0; i < ${WAVES}; i++) {
    vec4 wave = u_waves[i];
    if (wave.z <= 0.0) continue;
    float off = length(at - wave.xy) - 20.0 - u_ages[i] * 520.0;
    float ring = exp(-off * off / 60.0) * exp(-u_ages[i] * 3.6) * min(wave.z, 2.0) * 0.26 * clear;
    o += vec4(u_colours[i] * ring, ring);
  }
  // Eight bits a colour show as bands in a slow gradient; a grain of noise breaks them up.
  o = max(o + (cell(vec3(gl_FragCoord.xy, 1.0)) - 0.5) / 200.0 * step(0.002, o.a), 0.0);
}`;
