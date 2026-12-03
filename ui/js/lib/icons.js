// Velocity icon set: original 24x24 stroke icons, drawn as SVG path data.
// Each entry is one path (`d`) or a list of paths; `icon()` in dom.js renders
// them with a 1.75 stroke, round caps and joins.

const ring = "M12 3.5a8.5 8.5 0 1 0 0 17 8.5 8.5 0 0 0 0-17z";
const dotAt = (x, y) => `M${x} ${y - 1}a1 1 0 1 0 0 2 1 1 0 0 0 0-2z`;
const lens = "M11 4.5a6.5 6.5 0 1 0 0 13 6.5 6.5 0 0 0 0-13z";
// The road of the route glyphs: from its start in the lower left, through
// two bends, to the upper right, where each one draws its own end.
const routeStart = "M5.5 16.75a2.25 2.25 0 1 0 0 4.5 2.25 2.25 0 0 0 0-4.5z";
const routeRoad = (end) => `M7.75 19h5.75a3 3 0 0 0 0-6h-5a3 3 0 0 1 0-6H${end}`;

export const ICONS = {
  // Navigation
  back: ["M19 12H5.5", "M11 5.5 4.5 12l6.5 6.5"],
  forward: ["M5 12h13.5", "M13 5.5l6.5 6.5-6.5 6.5"],
  reload: ["M19.3 14a7.5 7.5 0 1 1-2-7.3L19.5 9", "M19.5 4.5V9H15"],
  close: ["M6.5 6.5l11 11", "M17.5 6.5l-11 11"],
  home: ["M4 11.5l8-7 8 7", "M6.5 10v9.5h11V10", "M10 19.5v-5h4v5"],
  plus: ["M12 5v14", "M5 12h14"],
  minus: "M5 12h14",
  check: "M5 12.5l4.5 4.5L19 7.5",
  "chevron-down": "M6 9.5l6 6 6-6",
  "chevron-up": "M6 14.5l6-6 6 6",
  "chevron-right": "M9.5 6l6 6-6 6",
  "chevron-left": "M14.5 6l-6 6 6 6",
  external: ["M10 5H5v14h14v-5", "M13.5 4.5h6v6", "M19.5 4.5 11 13"],

  // Window controls (drawn on a 24 grid, rendered small)
  "win-minimize": "M6 12.5h12",
  "win-maximize": "M6.5 6.5h11v11h-11z",
  "win-restore": ["M6 9h9v9H6z", "M9 9V6h9v9h-3"],
  "win-close": ["M6.5 6.5l11 11", "M17.5 6.5l-11 11"],

  // Menus
  menu: [dotAt(12, 5.5), dotAt(12, 12), dotAt(12, 18.5)],
  more: [dotAt(5.5, 12), dotAt(12, 12), dotAt(18.5, 12)],
  dot: "M12 10.5a1.5 1.5 0 1 0 0 3 1.5 1.5 0 0 0 0-3z",

  // Address bar
  search: [lens, "M16 16l4 4"],
  lock: ["M6.5 11h11v8.5h-11z", "M8.5 11V8a3.5 3.5 0 0 1 7 0v3"],
  key: ["M8 11.5a3.5 3.5 0 1 0 0 7 3.5 3.5 0 0 0 0-7z", "M10.5 12.5 19.5 3.5", "M16 7l2.5 2.5", "M13.5 9.5l2 2"],
  alert: ["M12 4.5 3.5 19h17z", "M12 10v4.5", "M12 16.9v.2"],
  info: [ring, "M12 11v5.5", "M12 7.8v.2"],
  globe: [
    ring,
    "M3.5 12h17",
    "M12 3.5c2.5 2.3 3.8 5.2 3.8 8.5s-1.3 6.2-3.8 8.5c-2.5-2.3-3.8-5.2-3.8-8.5S9.5 5.8 12 3.5z",
  ],
  star:
    "M12 3.5l2.17 5.51 5.91.36-4.56 3.77 1.48 5.74L12 15.7l-5 3.18 1.48-5.74-4.56-3.77 5.91-.36z",
  file: ["M7 3.5h7l4 4v13H7z", "M14 3.5v4h4"],

  // Features
  shield: "M12 3.5 5 6v5.5c0 4.3 2.9 7.7 7 9 4.1-1.3 7-4.7 7-9V6z",
  "shield-check": [
    "M12 3.5 5 6v5.5c0 4.3 2.9 7.7 7 9 4.1-1.3 7-4.7 7-9V6z",
    "M9 12l2.2 2.2 4-4.2",
  ],
  download: ["M12 4v11", "M7.5 10.5 12 15l4.5-4.5", "M5 19.5h14"],
  upload: ["M12 15V4", "M7.5 8.5 12 4l4.5 4.5", "M5 19.5h14"],
  history: [ring, "M12 7.5V12l3 2"],
  bookmark: "M7 4h10v16.5l-5-3.6-5 3.6z",
  folder: "M3.5 6.5h6l2 2.5h9v10h-17z",
  settings: [
    "M4 7h9",
    "M17 7h3",
    "M4 12h3",
    "M11 12h9",
    "M4 17h11",
    "M19 17h1",
    "M15 5v4",
    "M9 10v4",
    "M17 15v4",
  ],
  proxy: ["M5 5h14v5.5H5z", "M5 13.5h14V19H5z", "M8.5 7.7v.1", "M8.5 16.2v.1", "M12 7.75h4", "M12 16.25h4"],
  // The route chip's own pictures (shields stand for content blocking): a
  // route through a proxy; the same route ending in a lock when nothing may
  // go out directly; ending in an alert when it is blocked or down.
  route: [routeStart, routeRoad(16.25), "M18.5 4.75a2.25 2.25 0 1 0 0 4.5 2.25 2.25 0 0 0 0-4.5z"],
  "route-lock": [routeStart, routeRoad(13), "M15.75 6h6v4.5h-6z", "M17 6V4.5a1.75 1.75 0 0 1 3.5 0V6"],
  "route-alert": [routeStart, routeRoad(15), "M18.75 3.5v5", "M18.75 11.65v.1"],
  shuffle: [
    "M4.5 7h3.3c1.5 0 2.9.8 3.6 2.1l1.2 2.1 1.2 2.1c.7 1.3 2.1 2.1 3.6 2.1h2.1",
    "M17 12.6l2.8 2.8-2.8 2.8",
    "M4.5 17h3.3c1 0 1.9-.4 2.6-1",
    "M13.6 8.2c.7-.7 1.700-1.200 2.800-1.200h3.100",
    "M17 4.200l2.800 2.800-2.800 2.800",
  ],
  rotate: [
    "M4.5 11a7.500 7.500 0 0 1 13.200-4.300L19.500 9",
    "M19.500 4.500V9H15",
    "M19.500 13a7.500 7.500 0 0 1-13.200 4.300L4.500 15",
    "M4.500 19.500V15H9",
  ],
  zap: "M13 3 5 13.500h6L10.500 21 19 10h-6z",
  activity: "M3.500 12h4l2.500-7 4 14 2.500-7h4",
  cpu: [
    "M7.500 7.500h9v9h-9z",
    "M10 4v3.500",
    "M14 4v3.500",
    "M10 16.500V20",
    "M14 16.500V20",
    "M4 10h3.500",
    "M4 14h3.500",
    "M16.500 10H20",
    "M16.500 14H20",
  ],
  database: [
    "M5 6.500c0-1.700 3.100-3 7-3s7 1.300 7 3-3.100 3-7 3-7-1.300-7-3z",
    "M5 6.500v11c0 1.700 3.100 3 7 3s7-1.300 7-3v-11",
    "M5 12c0 1.700 3.100 3 7 3s7-1.300 7-3",
  ],
  user: [
    "M12 4.500a3.500 3.500 0 1 0 0 7 3.500 3.500 0 0 0 0-7z",
    "M5 19.500c.600-3.300 3.400-5.500 7-5.500s6.400 2.200 7 5.500",
  ],
  private: [
    "M3.500 9.500c2.500-1.500 5.300-2 8.500-2s6 .500 8.500 2c0 4-1.800 7-4.300 7-1.700 0-2.700-1.500-4.200-1.500s-2.500 1.500-4.200 1.500c-2.500 0-4.300-3-4.300-7z",
    dotAt(8.5, 11.5),
    dotAt(15.5, 11.5),
  ],
  power: ["M12 3.500v8", "M7 6.500a7.500 7.500 0 1 0 10 0"],
  timer: ["M12 7a6.500 6.500 0 1 0 0 13 6.500 6.500 0 0 0 0-13z", "M12 10v3.500", "M9.500 3.500h5"],
  flag: ["M5.500 20.500V4", "M5.500 4.500h11l-2 4 2 4h-11"],
  link: [
    "M10 14a4 4 0 0 0 5.700 0l3-3a4 4 0 0 0-5.700-5.700l-1 1",
    "M14 10a4 4 0 0 0-5.700 0l-3 3a4 4 0 0 0 5.700 5.700l1-1",
  ],
  eye: [
    "M3 12c1.500-3.800 4.800-6.500 9-6.500s7.500 2.700 9 6.500c-1.500 3.800-4.800 6.500-9 6.500S4.500 15.800 3 12z",
    "M12 9.500a2.500 2.500 0 1 0 0 5 2.500 2.500 0 0 0 0-5z",
  ],
  filter: "M4 5.500h16l-6.200 7.300v6.200l-3.600-1.800v-4.400z",
  plug: [
    "M9 3.500V8",
    "M15 3.500V8",
    "M6.500 8h11v3.500a5.500 5.500 0 0 1-11 0z",
    "M12 17v3.500",
  ],
  // Extensions: a piece with a knob on its top and on its right side.
  puzzle: "M4.250 19.750V8.250h3.500a2.600 2.600 0 1 1 4.500 0h3.500v3.500a2.600 2.600 0 1 1 0 4.500v3.500z",

  // Actions
  trash: ["M5 7h14", "M9.500 7V4.500h5V7", "M7 7l.800 12.500h8.400L17 7", "M10 10.500V16", "M14 10.500V16"],
  edit: [
    "M4.500 19.500l.900-4L15.800 5.100a1.800 1.800 0 0 1 2.600 0l.500.500a1.800 1.800 0 0 1 0 2.600L8.500 18.600z",
    "M14 7l3 3",
  ],
  copy: ["M9 9h10.500v10.500H9z", "M5 15V4.500h10.500"],
  pin: ["M9 4.500h6l-1 5.500 3 3.500H7l3-3.500z", "M12 13.500V20"],
  play: "M7.500 4.500 19 12 7.500 19.500z",
  pause: ["M8 5v14", "M16 5v14"],
  volume: [
    "M4.500 9.500H8l4.500-4v13L8 14.500H4.500z",
    "M16 9a4.200 4.200 0 0 1 0 6",
    "M18.400 6.600a7.600 7.600 0 0 1 0 10.800",
  ],
  "volume-off": ["M4.500 9.500H8l4.500-4v13L8 14.500H4.500z", "M16 9.500l5 5", "M21 9.500l-5 5"],
  printer: ["M7 9V4.500h10V9", "M7 16.500H4.500V9h15v7.500H17", "M7 13.500h10v6H7z"],
  code: ["M8.500 7.500 4 12l4.500 4.500", "M15.500 7.500 20 12l-4.500 4.500", "M13.500 5l-3 14"],
  "zoom-in": [lens, "M16 16l4 4", "M11 8.500v5", "M8.500 11h5"],
  "zoom-out": [lens, "M16 16l4 4", "M8.500 11h5"],
  window: ["M4 5h16v14H4z", "M4 9h16"],
  // A window whose first tab is open onto the page (not a folder).
  tab: ["M3.500 5.500h17v13h-17z", "M10 5.500v4h10.500"],
  fullscreen: ["M4 9V4h5", "M15 4h5v5", "M20 15v5h-5", "M9 20H4v-5"],
  moon: "M19.500 14.200A8 8 0 0 1 9.800 4.500a8 8 0 1 0 9.700 9.700z",
  sun: [
    "M12 8.500a3.500 3.500 0 1 0 0 7 3.500 3.500 0 0 0 0-7z",
    "M12 3v2",
    "M12 19v2",
    "M3 12h2",
    "M19 12h2",
    "M5.600 5.600 7 7",
    "M17 17l1.400 1.400",
    "M5.600 18.400 7 17",
    "M17 7l1.400-1.400",
  ],
  monitor: ["M4 5h16v11H4z", "M9 20h6", "M12 16v4"],
};
