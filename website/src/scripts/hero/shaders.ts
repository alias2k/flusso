/** Every strand is drawn by these two programs: the page only says what time it is and which sinks are paused. */
export const VERTEX = `#version 300 es
in vec2 place;
in vec2 normal;
in float along;
in float side;
in float seed;
in float table;
in float sink;

uniform vec2 size;
uniform float time;
uniform vec3 pointer;

out float vAlong;
out float vSide;
out float vSeed;
flat out int vTable;
flat out int vSink;

const float HALF_WIDTH = 3.0;

void main() {
  float sway = sin(place.x * 0.006 - time * 0.9 + seed * 6.283) * 2.2 + sin(place.x * 0.013 + time * 0.6) * 1.4;
  vec2 at = place + vec2(0.0, sway);
  vec2 away = at - pointer.xy;
  float near = exp(-dot(away, away) / 16000.0) * pointer.z;
  at += normal * near * (seed - 0.5) * 90.0;
  at += normal * side * HALF_WIDTH;
  vec2 clip = at / size * 2.0 - 1.0;
  gl_Position = vec4(clip.x, -clip.y, 0.0, 1.0);
  vAlong = along;
  vSide = side * HALF_WIDTH;
  vSeed = seed;
  vTable = int(table);
  vSink = int(sink);
}`;

export const FRAGMENT = `#version 300 es
precision highp float;

in float vAlong;
in float vSide;
in float vSeed;
flat in int vTable;
flat in int vSink;

uniform vec3 tables[3];
uniform vec3 water;
uniform float trunk;
uniform float gate[3];
uniform float waiting[3];
uniform float paused[3];
uniform float rush[3];
uniform float front;
uniform int changed;
uniform float glow;
uniform float line;

out vec4 colour;

const float PACKETS = 1.9;
const float TAIL = 0.13;

float stroke(float halfWidth) {
  return 1.0 - smoothstep(halfWidth - 0.5, halfWidth + 0.5, abs(vSide));
}

void main() {
  bool built = vAlong > 0.0;
  vec3 ink = mix(tables[vTable], water, smoothstep(-0.16, 0.0, vAlong));

  float cycle = fract(vAlong * PACKETS - trunk + vSeed);
  float packet = pow(smoothstep(1.0 - TAIL, 1.0, cycle), 2.0) * (1.0 - smoothstep(0.996, 1.0, cycle));

  // Documents stop where the queue in front of a paused sink ends, and that queue starts at the sink.
  float queue = waiting[vSink];
  float queued = step(gate[vSink] - queue - vSeed * 0.02, vAlong) * step(0.001, queue);
  float past = step(gate[vSink], vAlong);
  float dash = step(0.45, fract(vAlong * 70.0 - rush[vSink] + vSeed));
  float backlog = queued * dash * mix(1.0, (1.0 - paused[vSink]) * min(1.0, queue * 12.0), past);
  packet *= 1.0 - max(queued, past * paused[vSink]);

  float follows = built || vTable == changed ? 1.0 : 0.0;
  float behind = front - vAlong;
  float commit = follows * step(0.0, behind) * exp(-max(behind, 0.0) * 9.0) * (1.0 - past * paused[vSink]);

  float bright = clamp(max(max(packet, backlog * 0.85), commit), 0.0, 1.0);
  float alpha = max(stroke(0.55) * line, stroke(mix(0.55, 1.5, bright) + commit * 0.9) * bright);
  colour = vec4(ink * alpha, alpha * (1.0 - glow));
}`;
