import * as THREE from "three";
import { OrbitControls } from "three/examples/jsm/controls/OrbitControls.js";
import { api, ApiError, errorMessage } from "../lib/api";
import { onEvent, startEvents, debounce } from "../lib/events";
import { projectId } from "../lib/session";
import { clear, el, showEmpty } from "../lib/dom";
import { toast } from "../lib/toast";

type Vec3 = [number, number, number];
type Box = { id: string; name: string; pos: Vec3; size: Vec3; yaw: number };
type Figure = {
  id: string;
  name: string;
  element?: string | null;
  version?: string | null;
  pos: [number, number];
  yaw: number;
  pose: string;
};
type CameraBody = { pos: Vec3; at: Vec3 };
type Camera = {
  lens_mm: number;
  start: CameraBody;
  end?: CameraBody;
  aspect?: string;
  roll_deg?: number;
  height_m?: number;
};
type SceneSet = {
  floor: { w: number; d: number };
  boxes: Box[];
  figures: Figure[];
  overrides?: Record<string, unknown>;
  kept?: Record<string, unknown>;
  light?: string;
  matte?: number;
};
type Shot = { id: string; scene: string; n: number; number: string; text: string };
type SceneRow = { text?: string; omitted?: boolean };
type ScriptRead = {
  state?: { scenes?: Record<string, SceneRow>; order?: string[] };
  derived?: { shots?: Shot[]; numbers?: Record<string, string> };
};
type Proposal = { id: string; by: string; scene: string; label: string; at: string; state: string; shots?: string[] };
type PrevizRead = {
  ok?: boolean;
  reason_code?: string | null;
  message?: string | null;
  revision?: number;
  scenes?: Record<string, SceneSet>;
  cameras?: Record<string, Camera>;
  shot_plan_revision?: number;
  proposals?: Proposal[];
};

const SENSOR_H = 24;
let previz: PrevizRead | null = null;
let script: ScriptRead | null = null;
let sceneId = "";
let shotId = "";
let sceneSet: SceneSet | null = null;
let cameras: Record<string, Camera> = {};
let previzRevision = 0;
let shotRevision = 0;
let selectedFigure: string | null = null;
let selectedBox: string | null = null;
let mode: "orbit" | "camera" = "orbit";
let loading = false;

let renderer: THREE.WebGLRenderer | null = null;
let scene3: THREE.Scene | null = null;
let camera3: THREE.PerspectiveCamera | null = null;
let controls: OrbitControls | null = null;
let ambient: THREE.AmbientLight | null = null;
let sun: THREE.DirectionalLight | null = null;
let world: THREE.Group | null = null;
let figureGroup: THREE.Group | null = null;
let boxGroup: THREE.Group | null = null;
let cameraGroup: THREE.Group | null = null;

const raycaster = new THREE.Raycaster();
const pointerVec = new THREE.Vector2();
const floorPlane = new THREE.Plane(new THREE.Vector3(0, 1, 0), 0);
let orbitPose: { position: THREE.Vector3; target: THREE.Vector3 } | null = null;
let dragging: { id: string; offset: THREE.Vector2 } | null = null;
let pointerStart: { x: number; y: number } | null = null;

function sceneHeading(id: string): string {
  return script?.state?.scenes?.[id]?.text?.split("\n")[0]?.trim() || id;
}

function sceneShots(): Shot[] {
  return (script?.derived?.shots ?? []).filter((shot) => shot.scene === sceneId);
}

function shotNumber(id: string): string {
  return (script?.derived?.shots ?? []).find((shot) => shot.id === id)?.number ?? id;
}

function setStatus(text: string, tone = "muted"): void {
  const node = document.getElementById("previz-status");
  if (!node) return;
  node.textContent = text;
  node.className = "rounded-lg border px-3 py-2 text-xs " +
    (tone === "error"
      ? "border-danger/40 bg-danger/10 text-danger"
      : tone === "ok"
        ? "border-ok/40 bg-ok/10 text-ok"
        : "border-line bg-surface-raised text-muted");
}

function initThree(): void {
  if (renderer) return;
  const wrap = document.getElementById("previz-canvas-wrap");
  if (!wrap) return;
  renderer = new THREE.WebGLRenderer({ antialias: true, alpha: false });
  renderer.setPixelRatio(Math.min(2, window.devicePixelRatio || 1));
  renderer.domElement.className = "previz-canvas";
  wrap.append(renderer.domElement);
  scene3 = new THREE.Scene();
  scene3.background = new THREE.Color("#161b20");
  camera3 = new THREE.PerspectiveCamera(40, 1, 0.03, 300);
  camera3.position.set(7, 5, 9);
  controls = new OrbitControls(camera3, renderer.domElement);
  controls.enableDamping = true;
  controls.dampingFactor = 0.08;
  controls.target.set(0, 1, 0);
  controls.maxPolarAngle = Math.PI * 0.49;
  ambient = new THREE.AmbientLight(0xffffff, 0.65);
  sun = new THREE.DirectionalLight(0xffffff, 1.1);
  sun.position.set(5, 9, 6);
  scene3.add(ambient, sun);
  world = new THREE.Group();
  scene3.add(world);
  const resize = () => {
    if (!renderer || !camera3 || !wrap) return;
    const width = Math.max(1, wrap.clientWidth);
    const height = Math.max(1, wrap.clientHeight);
    renderer.setSize(width, height, false);
    camera3.aspect = width / height;
    camera3.updateProjectionMatrix();
  };
  new ResizeObserver(resize).observe(wrap);
  resize();
  renderer.setAnimationLoop(() => {
    controls?.update();
    if (renderer && scene3 && camera3) renderer.render(scene3, camera3);
  });
  renderer.domElement.addEventListener("pointerdown", onPointerDown);
  renderer.domElement.addEventListener("pointermove", onPointerMove);
  renderer.domElement.addEventListener("pointerup", onPointerUp);
  renderer.domElement.addEventListener("pointercancel", onPointerUp);
}

function disposeGroup(group: THREE.Group | null): void {
  if (!group) return;
  group.traverse((object) => {
    const mesh = object as THREE.Mesh;
    mesh.geometry?.dispose();
    const material = mesh.material as THREE.Material | THREE.Material[] | undefined;
    if (Array.isArray(material)) material.forEach((item) => item.dispose());
    else material?.dispose();
  });
  world?.remove(group);
}

function labelSprite(text: string, color = "#e7e5e2"): THREE.Sprite {
  const canvas = document.createElement("canvas");
  canvas.width = 256;
  canvas.height = 64;
  const ctx = canvas.getContext("2d");
  if (ctx) {
    ctx.fillStyle = "rgba(16,19,21,0.72)";
    ctx.fillRect(0, 0, 256, 64);
    ctx.fillStyle = color;
    ctx.font = "600 26px ui-monospace, monospace";
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.fillText(text.slice(0, 22), 128, 33);
  }
  const texture = new THREE.CanvasTexture(canvas);
  const material = new THREE.SpriteMaterial({ map: texture, transparent: true, depthTest: false });
  const sprite = new THREE.Sprite(material);
  sprite.scale.set(1.9, 0.48, 1);
  return sprite;
}

function kitColor(name: string): string {
  const value = name.toLowerCase();
  const kits: Array<[RegExp, string]> = [
    [/water|sea|harbour|harbor/, "#2f5a70"],
    [/pier|dock|hull|boat|ferry/, "#6a5236"],
    [/lighthouse|tower/, "#7f8790"],
    [/rock|shore/, "#4d4a43"],
    [/cabin|room|wall/, "#5a4a3d"],
    [/lamp|lantern/, "#c9a35c"],
    [/console|desk|table/, "#6b5137"],
    [/bench|chair|crate|suitcase|bollard|rope/, "#7a6247"]
  ];
  return kits.find(([pattern]) => pattern.test(value))?.[1] ?? "#59616a";
}

function addBox(root: THREE.Group, box: Box): void {
  const geometry = new THREE.BoxGeometry(box.size[0], box.size[1], box.size[2]);
  const color = kitColor(box.name);
  const material = new THREE.MeshStandardMaterial({
    color,
    roughness: 0.85,
    metalness: 0.05,
    transparent: true,
    opacity: 0.72
  });
  const mesh = new THREE.Mesh(geometry, material);
  mesh.position.set(box.pos[0], box.pos[1], box.pos[2]);
  mesh.rotation.y = THREE.MathUtils.degToRad(box.yaw || 0);
  mesh.userData.boxId = box.id;
  root.add(mesh);
  const edges = new THREE.LineSegments(
    new THREE.EdgesGeometry(geometry),
    new THREE.LineBasicMaterial({ color: selectedBox === box.id ? 0xf0d5a6 : 0x1a1f23 })
  );
  edges.position.copy(mesh.position);
  edges.rotation.copy(mesh.rotation);
  edges.userData.boxId = box.id;
  root.add(edges);
}

function addFigure(root: THREE.Group, figure: Figure): void {
  const group = new THREE.Group();
  group.position.set(figure.pos[0], 0, figure.pos[1]);
  group.rotation.y = THREE.MathUtils.degToRad(figure.yaw || 0);
  const sitting = figure.pose === "sit";
  const height = sitting ? 0.58 : 1.05;
  const body = new THREE.Mesh(
    new THREE.CylinderGeometry(0.18, 0.24, height, 10),
    new THREE.MeshStandardMaterial({
      color: selectedFigure === figure.id ? 0xd6a85f : 0x8f9aa3,
      roughness: 0.8
    })
  );
  body.position.y = height / 2 + (sitting ? 0.18 : 0);
  body.userData.figureId = figure.id;
  group.add(body);
  const head = new THREE.Mesh(
    new THREE.SphereGeometry(0.14, 14, 10),
    new THREE.MeshStandardMaterial({ color: 0xbfc6cb, roughness: 0.7 })
  );
  head.position.y = height + (sitting ? 0.2 : 0.18);
  head.userData.figureId = figure.id;
  group.add(head);
  const nose = new THREE.Mesh(
    new THREE.ConeGeometry(0.045, 0.12, 8),
    new THREE.MeshStandardMaterial({ color: 0x30363b })
  );
  nose.rotation.x = Math.PI / 2;
  nose.position.set(0, head.position.y, 0.14);
  nose.userData.figureId = figure.id;
  group.add(nose);
  if (selectedFigure === figure.id) {
    const ring = new THREE.Mesh(
      new THREE.RingGeometry(0.34, 0.4, 32),
      new THREE.MeshBasicMaterial({ color: 0xd6a85f, side: THREE.DoubleSide })
    );
    ring.rotation.x = -Math.PI / 2;
    ring.position.y = 0.015;
    group.add(ring);
  }
  const sprite = labelSprite(figure.name || "Figure", selectedFigure === figure.id ? "#f0d5a6" : "#dfe3e6");
  sprite.position.set(0, height + 0.55, 0);
  group.add(sprite);
  root.add(group);
}

function addCameraRig(root: THREE.Group, id: string, camera: Camera): void {
  const selected = id === shotId;
  const color = selected ? 0xd6a85f : 0x84b7cf;
  const start = new THREE.Vector3(...camera.start.pos);
  const target = new THREE.Vector3(...camera.start.at);
  const direction = target.clone().sub(start).normalize();
  const line = new THREE.Line(
    new THREE.BufferGeometry().setFromPoints([start, target]),
    new THREE.LineBasicMaterial({ color, transparent: true, opacity: selected ? 0.95 : 0.55 })
  );
  line.userData.shotId = id;
  root.add(line);
  const cone = new THREE.Mesh(
    new THREE.ConeGeometry(0.09, 0.28, 10),
    new THREE.MeshStandardMaterial({ color, emissive: color, emissiveIntensity: selected ? 0.4 : 0.1 })
  );
  cone.quaternion.setFromUnitVectors(new THREE.Vector3(0, 1, 0), direction);
  cone.position.copy(start);
  cone.userData.shotId = id;
  root.add(cone);
  const right = new THREE.Vector3().crossVectors(direction, new THREE.Vector3(0, 1, 0)).normalize();
  if (right.lengthSq() < 0.01) right.set(1, 0, 0);
  const up = new THREE.Vector3().crossVectors(right, direction).normalize();
  const distance = 0.7;
  const halfW = distance * 0.32;
  const halfH = halfW * 0.62;
  const center = start.clone().add(direction.clone().multiplyScalar(distance));
  const corners = [
    center.clone().add(right.clone().multiplyScalar(halfW)).add(up.clone().multiplyScalar(halfH)),
    center.clone().add(right.clone().multiplyScalar(-halfW)).add(up.clone().multiplyScalar(halfH)),
    center.clone().add(right.clone().multiplyScalar(-halfW)).add(up.clone().multiplyScalar(-halfH)),
    center.clone().add(right.clone().multiplyScalar(halfW)).add(up.clone().multiplyScalar(-halfH))
  ];
  const frustumPoints: THREE.Vector3[] = [];
  for (let index = 0; index < 4; index += 1) {
    frustumPoints.push(start.clone(), corners[index], corners[index], corners[(index + 1) % 4]);
  }
  const frustum = new THREE.LineSegments(
    new THREE.BufferGeometry().setFromPoints(frustumPoints),
    new THREE.LineBasicMaterial({ color, transparent: true, opacity: selected ? 0.85 : 0.35 })
  );
  frustum.userData.shotId = id;
  root.add(frustum);
  const sprite = labelSprite(shotNumber(id), selected ? "#f0d5a6" : "#b9d4e2");
  sprite.position.copy(start).add(new THREE.Vector3(0, 0.35, 0));
  sprite.userData.shotId = id;
  root.add(sprite);
}

function applyLighting(): void {
  if (!scene3 || !ambient || !sun) return;
  const heading = sceneHeading(sceneId).toUpperCase();
  let light = sceneSet?.light && sceneSet.light !== "auto" ? sceneSet.light : "";
  if (!light) {
    if (heading.includes("NIGHT")) light = "night";
    else if (heading.includes("DUSK")) light = "dusk";
    else if (heading.includes("DAWN")) light = "dawn";
    else light = "day";
  }
  const palette: Record<string, { bg: string; ambient: number; sun: number; floor: string }> = {
    night: { bg: "#0c121b", ambient: 0.35, sun: 0.45, floor: "#252a2e" },
    dusk: { bg: "#5a4650", ambient: 0.6, sun: 0.8, floor: "#4a4038" },
    dawn: { bg: "#8a6b5f", ambient: 0.65, sun: 0.85, floor: "#4f453d" },
    day: { bg: "#91a7b8", ambient: 0.85, sun: 1.2, floor: "#586068" },
    auto: { bg: "#161b20", ambient: 0.65, sun: 1.1, floor: "#3b4248" }
  };
  const value = palette[light] ?? palette.auto;
  scene3.background = new THREE.Color(value.bg);
  scene3.fog = new THREE.Fog(value.bg, 16, 80);
  ambient.intensity = value.ambient;
  sun.intensity = value.sun;
  const floor = world?.getObjectByName("floor");
  if (floor) {
    const material = (floor as THREE.Mesh).material as THREE.MeshStandardMaterial;
    material.color.set(value.floor);
  }
  document.getElementById("previz-canvas-wrap")?.setAttribute("data-light", light);
}

function rebuild(): void {
  initThree();
  if (!scene3 || !world || !sceneSet) return;
  if (figureGroup) disposeGroup(figureGroup);
  if (boxGroup) disposeGroup(boxGroup);
  if (cameraGroup) disposeGroup(cameraGroup);
  const floorGroup = new THREE.Group();
  const floorGeometry = new THREE.PlaneGeometry(sceneSet.floor.w, sceneSet.floor.d);
  const floorMaterial = new THREE.MeshStandardMaterial({ color: "#3b4248", roughness: 0.95 });
  const floor = new THREE.Mesh(floorGeometry, floorMaterial);
  floor.rotation.x = -Math.PI / 2;
  floor.name = "floor";
  floorGroup.add(floor);
  const grid = new THREE.GridHelper(Math.max(sceneSet.floor.w, sceneSet.floor.d), 20, 0x66707a, 0x333a40);
  grid.position.y = 0.004;
  floorGroup.add(grid);
  world.add(floorGroup);

  boxGroup = new THREE.Group();
  for (const box of sceneSet.boxes) addBox(boxGroup, box);
  world.add(boxGroup);
  figureGroup = new THREE.Group();
  for (const figure of sceneSet.figures) addFigure(figureGroup, figure);
  world.add(figureGroup);
  cameraGroup = new THREE.Group();
  for (const [id, camera] of Object.entries(cameras)) addCameraRig(cameraGroup, id, camera);
  world.add(cameraGroup);
  applyLighting();
}

function fillSceneSelect(): void {
  const select = document.getElementById("previz-scene") as HTMLSelectElement | null;
  if (!select) return;
  select.replaceChildren();
  const scenes = script?.state?.scenes ?? {};
  const order = (script?.state?.order ?? Object.keys(scenes)).filter((id) => id in scenes && !scenes[id].omitted);
  for (const id of order) {
    const option = el("option", "", sceneHeading(id));
    option.value = id;
    select.append(option);
  }
  if (sceneId) select.value = sceneId;
}

function fillShotSelect(): void {
  const select = document.getElementById("previz-shot") as HTMLSelectElement | null;
  if (!select) return;
  select.replaceChildren();
  const shots = sceneShots();
  for (const shot of shots) {
    const option = el("option", "", `${shot.number} · ${shot.text}`);
    option.value = shot.id;
    select.append(option);
  }
  if (shotId) select.value = shotId;
}

function renderSetControls(): void {
  const container = document.getElementById("previz-set-controls");
  if (!container || !sceneSet) return;
  clear(container);
  const note = document.getElementById("previz-scene-note");
  if (note) note.textContent = sceneHeading(sceneId);
  const light = el("label", "block text-[11px] text-muted");
  light.append(document.createTextNode("Light"));
  const lightSelect = el("select", "mt-1 w-full rounded-md border border-line bg-surface px-2 py-1.5 text-xs text-ink");
  for (const value of ["auto", "day", "dawn", "dusk", "night"]) {
    const option = el("option", "", value);
    option.value = value;
    lightSelect.append(option);
  }
  lightSelect.value = sceneSet.light ?? "auto";
  light.append(lightSelect);
  const width = numberField("Floor width", sceneSet.floor.w, 1, 200, 0.5);
  const depth = numberField("Floor depth", sceneSet.floor.d, 1, 200, 0.5);
  const apply = el("button", "rounded-md bg-accent px-3 py-1.5 text-xs font-medium text-surface hover:opacity-90", "Apply set");
  apply.type = "button";
  apply.addEventListener("click", () => {
    void writeSet({
      light: lightSelect.value,
      floor: { w: Number(width.input.value) || 8, d: Number(depth.input.value) || 8 }
    }, "Set light and floor");
  });
  container.append(light, width.wrap, depth.wrap, apply);
}

function numberField(label: string, value: number, min: number, max: number, step: number): { wrap: HTMLElement; input: HTMLInputElement } {
  const wrap = el("label", "block text-[11px] text-muted");
  wrap.append(document.createTextNode(label));
  const input = el("input", "mt-1 w-full rounded-md border border-line bg-surface px-2 py-1.5 font-mono text-xs text-ink outline-none focus:border-accent");
  input.type = "number";
  input.min = String(min);
  input.max = String(max);
  input.step = String(step);
  input.value = String(value);
  wrap.append(input);
  return { wrap, input };
}

function renderInspector(): void {
  const container = document.getElementById("previz-inspector");
  if (!container || !sceneSet) return;
  clear(container);
  const figure = sceneSet.figures.find((item) => item.id === selectedFigure);
  const box = sceneSet.boxes.find((item) => item.id === selectedBox);
  if (!figure && !box) {
    container.append(el("p", "text-muted", "Select a figure or box in the view."));
    return;
  }
  if (figure) {
    const name = textField("Name", figure.name);
    const pose = el("label", "block text-[11px] text-muted");
    pose.append(document.createTextNode("Pose"));
    const poseSelect = el("select", "mt-1 w-full rounded-md border border-line bg-surface px-2 py-1.5 text-xs text-ink");
    for (const value of ["stand", "sit", "walk", "coil", "lean"]) {
      const option = el("option", "", value);
      option.value = value;
      poseSelect.append(option);
    }
    poseSelect.value = figure.pose;
    pose.append(poseSelect);
    const x = numberField("X", figure.pos[0], -100, 100, 0.1);
    const z = numberField("Z", figure.pos[1], -100, 100, 0.1);
    const yaw = numberField("Yaw", figure.yaw, -360, 360, 1);
    const grid = el("div", "grid grid-cols-2 gap-2");
    grid.append(x.wrap, z.wrap, yaw.wrap, pose);
    const apply = el("button", "rounded-md bg-accent px-3 py-1.5 text-xs font-medium text-surface hover:opacity-90", "Apply figure");
    apply.type = "button";
    apply.addEventListener("click", () => {
      void writeFigure({
        id: figure.id,
        name: name.input.value,
        pos: [Number(x.input.value) || 0, Number(z.input.value) || 0],
        yaw: Number(yaw.input.value) || 0,
        pose: poseSelect.value
      });
    });
    const remove = el("button", "rounded-md border border-danger/40 px-3 py-1.5 text-xs text-danger hover:bg-danger/10", "Remove");
    remove.type = "button";
    remove.addEventListener("click", () => {
      const figures = sceneSet!.figures.filter((item) => item.id !== figure.id);
      const overrides = sceneSet!.overrides ?? {};
      void writeSet({ figures, overrides }, `Remove ${figure.name || figure.id}`);
    });
    const row = el("div", "flex gap-2");
    row.append(apply, remove);
    container.append(name.wrap, grid, row);
    return;
  }
  if (box) {
    const name = textField("Name", box.name);
    const x = numberField("X", box.pos[0], -100, 100, 0.1);
    const y = numberField("Y", box.pos[1], -5, 50, 0.1);
    const z = numberField("Z", box.pos[2], -100, 100, 0.1);
    const w = numberField("Width", box.size[0], 0.05, 100, 0.1);
    const h = numberField("Height", box.size[1], 0.05, 100, 0.1);
    const d = numberField("Depth", box.size[2], 0.05, 100, 0.1);
    const yaw = numberField("Yaw", box.yaw, -360, 360, 1);
    const grid = el("div", "grid grid-cols-3 gap-2");
    grid.append(x.wrap, y.wrap, z.wrap, w.wrap, h.wrap, d.wrap, yaw.wrap);
    const apply = el("button", "rounded-md bg-accent px-3 py-1.5 text-xs font-medium text-surface hover:opacity-90", "Apply box");
    apply.type = "button";
    apply.addEventListener("click", () => {
      const boxes = sceneSet!.boxes.map((item) => item.id === box.id ? {
        id: box.id,
        name: name.input.value,
        pos: [Number(x.input.value) || 0, Number(y.input.value) || 0, Number(z.input.value) || 0] as Vec3,
        size: [Number(w.input.value) || 1, Number(h.input.value) || 1, Number(d.input.value) || 1] as Vec3,
        yaw: Number(yaw.input.value) || 0
      } : item);
      void writeSet({ boxes }, `Change ${box.name || box.id}`);
    });
    const remove = el("button", "rounded-md border border-danger/40 px-3 py-1.5 text-xs text-danger hover:bg-danger/10", "Remove");
    remove.type = "button";
    remove.addEventListener("click", () => {
      void writeSet({ boxes: sceneSet!.boxes.filter((item) => item.id !== box.id) }, `Remove ${box.name || box.id}`);
    });
    const row = el("div", "flex gap-2");
    row.append(apply, remove);
    container.append(name.wrap, grid, row);
  }
}

function textField(label: string, value: string): { wrap: HTMLElement; input: HTMLInputElement } {
  const wrap = el("label", "block text-[11px] text-muted");
  wrap.append(document.createTextNode(label));
  const input = el("input", "mt-1 w-full rounded-md border border-line bg-surface px-2 py-1.5 text-xs text-ink outline-none focus:border-accent");
  input.value = value;
  wrap.append(input);
  return { wrap, input };
}

function renderCameraPanel(): void {
  const container = document.getElementById("previz-camera");
  if (!container) return;
  clear(container);
  const label = document.getElementById("previz-shot-label");
  if (label) label.textContent = shotId ? shotNumber(shotId) : "—";
  if (!shotId) {
    container.append(el("p", "text-muted", "No shot in this scene."));
    return;
  }
  const camera = cameras[shotId];
  const lens = numberField("Lens mm", camera?.lens_mm ?? 35, 8, 1200, 0.5);
  container.append(lens.wrap);
  if (camera) {
    const details = el("div", "space-y-1 font-mono text-[10px] text-muted");
    details.append(el("p", "", `pos ${camera.start.pos.map((value) => value.toFixed(2)).join(", ")}`));
    details.append(el("p", "", `at ${camera.start.at.map((value) => value.toFixed(2)).join(", ")}`));
    if (camera.end) details.append(el("p", "", "moving shot"));
    container.append(details);
  } else {
    container.append(el("p", "text-muted", "No camera for this shot yet."));
  }
  const fromView = el("button", "w-full rounded-md bg-accent px-3 py-1.5 text-xs font-medium text-surface hover:opacity-90", "Set camera from view");
  fromView.type = "button";
  fromView.addEventListener("click", () => {
    if (!camera3 || !controls) return;
    const target = controls.target;
    const position = camera3.position;
    void writeCamera({
      lens_mm: Number(lens.input.value) || 35,
      start: {
        pos: [round(position.x), round(position.y), round(position.z)],
        at: [round(target.x), round(target.y), round(target.z)]
      }
    });
  });
  const view = el("button", "w-full rounded-md border border-line px-3 py-1.5 text-xs text-muted hover:border-accent/60 hover:text-ink", mode === "camera" ? "Back to orbit" : "View through camera");
  view.type = "button";
  view.addEventListener("click", () => setMode(mode === "camera" ? "orbit" : "camera"));
  const row = el("div", "grid gap-2");
  row.append(fromView, view);
  if (camera) {
    const clearCamera = el("button", "w-full rounded-md border border-danger/30 px-3 py-1.5 text-xs text-danger hover:bg-danger/10", "Clear camera");
    clearCamera.type = "button";
    clearCamera.addEventListener("click", () => void writeCamera(null));
    row.append(clearCamera);
  }
  container.append(row);
}

function round(value: number): number {
  return Math.round(value * 1000) / 1000;
}

function renderProposals(): void {
  const container = document.getElementById("previz-proposals");
  if (!container) return;
  const open = (previz?.proposals ?? []).filter((proposal) => proposal.state === "open");
  if (open.length === 0) {
    container.classList.add("hidden");
    return;
  }
  container.classList.remove("hidden");
  clear(container);
  container.append(el("p", "font-medium text-accent", "Agent changes to review"));
  for (const proposal of open) {
    const row = el("div", "mt-2 rounded-lg border border-line bg-surface px-2 py-2");
    row.append(el("p", "text-ink", proposal.label));
    row.append(el("p", "mt-0.5 font-mono text-[10px] text-muted", `${proposal.id} · ${proposal.shots?.length ?? 0} shots`));
    const actions = el("div", "mt-2 flex gap-2");
    for (const action of ["undo", "dismiss"] as const) {
      const button = el("button", "rounded border border-line px-2 py-1 text-[11px] text-muted hover:text-ink", action === "undo" ? "Undo" : "Dismiss");
      button.type = "button";
      button.addEventListener("click", () => void reviewProposal(proposal.id, action));
      actions.append(button);
    }
    row.append(actions);
    container.append(row);
  }
}

function renderAll(): void {
  fillSceneSelect();
  fillShotSelect();
  renderSetControls();
  renderInspector();
  renderCameraPanel();
  renderProposals();
  const revision = document.getElementById("previz-revision");
  if (revision) revision.textContent = `rev ${previzRevision}`;
  rebuild();
  if (mode === "camera") setMode("camera");
}

function setMode(next: "orbit" | "camera"): void {
  mode = next;
  const orbitButton = document.getElementById("previz-orbit");
  const cameraButton = document.getElementById("previz-camera-view");
  orbitButton?.setAttribute("class", "pointer-events-auto rounded-md border px-2 py-1 " +
    (next === "orbit" ? "border-accent/60 bg-surface-raised/90 text-accent" : "border-line bg-surface-raised/90 text-muted hover:text-ink"));
  cameraButton?.setAttribute("class", "pointer-events-auto rounded-md border px-2 py-1 " +
    (next === "camera" ? "border-accent/60 bg-surface-raised/90 text-accent" : "border-line bg-surface-raised/90 text-muted hover:text-ink"));
  if (!camera3 || !controls) return;
  if (next === "camera") {
    const camera = cameras[shotId];
    if (!camera) {
      toast("No camera for this shot", "error");
      mode = "orbit";
      return;
    }
    orbitPose ??= { position: camera3.position.clone(), target: controls.target.clone() };
    controls.enabled = false;
    camera3.position.set(...camera.start.pos);
    const target = new THREE.Vector3(...camera.start.at);
    camera3.lookAt(target);
    camera3.fov = 2 * THREE.MathUtils.radToDeg(Math.atan(SENSOR_H / (2 * (camera.lens_mm || 35))));
    camera3.updateProjectionMatrix();
  } else {
    controls.enabled = true;
    if (orbitPose) {
      camera3.position.copy(orbitPose.position);
      controls.target.copy(orbitPose.target);
      camera3.fov = 40;
      camera3.updateProjectionMatrix();
      orbitPose = null;
    }
  }
}

function updatePointer(event: PointerEvent): void {
  if (!renderer) return;
  const rect = renderer.domElement.getBoundingClientRect();
  pointerVec.set(((event.clientX - rect.left) / rect.width) * 2 - 1, -((event.clientY - rect.top) / rect.height) * 2 + 1);
  raycaster.setFromCamera(pointerVec, camera3!);
}

function pickFigure(): string | null {
  if (!figureGroup) return null;
  const hits = raycaster.intersectObject(figureGroup, true);
  for (const hit of hits) {
    let object: THREE.Object3D | null = hit.object;
    while (object) {
      if (typeof object.userData.figureId === "string") return object.userData.figureId;
      object = object.parent;
    }
  }
  return null;
}

function pickBox(): string | null {
  if (!boxGroup) return null;
  const hits = raycaster.intersectObject(boxGroup, true);
  for (const hit of hits) {
    let object: THREE.Object3D | null = hit.object;
    while (object) {
      if (typeof object.userData.boxId === "string") return object.userData.boxId;
      object = object.parent;
    }
  }
  return null;
}

function pickShot(): string | null {
  if (!cameraGroup) return null;
  const hits = raycaster.intersectObject(cameraGroup, true);
  for (const hit of hits) {
    let object: THREE.Object3D | null = hit.object;
    while (object) {
      if (typeof object.userData.shotId === "string") return object.userData.shotId;
      object = object.parent;
    }
  }
  return null;
}

function onPointerDown(event: PointerEvent): void {
  if (!renderer || !camera3) return;
  pointerStart = { x: event.clientX, y: event.clientY };
  updatePointer(event);
  const figureId = pickFigure();
  if (figureId) {
    selectedFigure = figureId;
    selectedBox = null;
    if (controls) controls.enabled = false;
    const figure = sceneSet?.figures.find((item) => item.id === figureId);
    if (figure) {
      const hit = raycaster.ray.intersectPlane(floorPlane, new THREE.Vector3());
      const offset = hit ? new THREE.Vector2(hit.x - figure.pos[0], hit.z - figure.pos[1]) : new THREE.Vector2();
      dragging = { id: figureId, offset };
      renderInspector();
      rebuild();
    }
    renderer.domElement.setPointerCapture(event.pointerId);
    return;
  }
  const boxId = pickBox();
  if (boxId) {
    selectedBox = boxId;
    selectedFigure = null;
    renderInspector();
    rebuild();
    return;
  }
  const pickedShot = pickShot();
  if (pickedShot) {
    shotId = pickedShot;
    fillShotSelect();
    renderCameraPanel();
    rebuild();
    if (mode === "camera") setMode("camera");
    return;
  }
}

function onPointerMove(event: PointerEvent): void {
  if (!dragging || !renderer || !camera3 || !sceneSet) return;
  updatePointer(event);
  const hit = raycaster.ray.intersectPlane(floorPlane, new THREE.Vector3());
  if (!hit) return;
  const x = round(hit.x - dragging.offset.x);
  const z = round(hit.z - dragging.offset.y);
  const figure = sceneSet.figures.find((item) => item.id === dragging!.id);
  if (!figure) return;
  figure.pos = [x, z];
  const group = figureGroup?.children.find((child) => child.userData.figureId === figure.id);
  const found = group ?? figureGroup?.children.find((child) => {
    let match = false;
    child.traverse((object) => {
      if (object.userData.figureId === figure.id) match = true;
    });
    return match;
  });
  if (found) found.position.set(x, 0, z);
}

function onPointerUp(event: PointerEvent): void {
  if (pointerStart && Math.hypot(event.clientX - pointerStart.x, event.clientY - pointerStart.y) < 4) {
    if (!dragging && !pickFigure() && !pickBox() && !pickShot()) {
      selectedFigure = null;
      selectedBox = null;
      renderInspector();
      rebuild();
    }
  }
  if (dragging) {
    const figure = sceneSet?.figures.find((item) => item.id === dragging!.id);
    dragging = null;
    if (controls) controls.enabled = mode === "orbit";
    if (figure) void writeFigure({ id: figure.id, pos: figure.pos }, true);
    try { renderer?.domElement.releasePointerCapture(event.pointerId); } catch { /* released */ }
  } else if (controls) {
    controls.enabled = mode === "orbit";
  }
  pointerStart = null;
}

async function load(): Promise<void> {
  const pid = projectId();
  const empty = document.getElementById("previz-empty");
  const body = document.getElementById("previz-body");
  if (!pid) {
    body?.classList.add("hidden");
    empty?.classList.remove("hidden");
    if (empty) showEmpty(empty, "No project selected", "Open a project to block its scenes.");
    return;
  }
  body?.classList.remove("hidden");
  empty?.classList.add("hidden");
  if (loading) return;
  loading = true;
  try {
    if (!script) {
      script = await api<ScriptRead>("/api/projects/script/read", {
        method: "POST",
        body: JSON.stringify({ project_ref: { project_id: pid }, view: "structured" })
      });
    }
    const scenes = script.state?.scenes ?? {};
    const order = (script.state?.order ?? Object.keys(scenes)).filter((id) => id in scenes && !scenes[id].omitted);
    if (order.length === 0) {
      setStatus("No scenes in the script yet.", "error");
      return;
    }
    if (!sceneId || !order.includes(sceneId)) sceneId = order[0];
    const answer = await api<PrevizRead>("/api/projects/previz/read", {
      method: "POST",
      body: JSON.stringify({ project_ref: { project_id: pid }, scene: sceneId })
    });
    if (answer.ok === false) throw new Error(answer.message ?? answer.reason_code ?? "Previz unavailable");
    previz = answer;
    previzRevision = answer.revision ?? 0;
    shotRevision = answer.shot_plan_revision ?? 0;
    sceneSet = answer.scenes?.[sceneId] ?? { floor: { w: 8, d: 8 }, boxes: [], figures: [], overrides: {}, kept: {} };
    cameras = answer.cameras ?? {};
    const shots = sceneShots();
    if (!shotId || !shots.some((shot) => shot.id === shotId)) {
      shotId = shots.find((shot) => cameras[shot.id])?.id ?? shots[0]?.id ?? "";
    }
    if (selectedFigure && !sceneSet.figures.some((item) => item.id === selectedFigure)) selectedFigure = null;
    if (selectedBox && !sceneSet.boxes.some((item) => item.id === selectedBox)) selectedBox = null;
    renderAll();
    setStatus(`rev ${previzRevision} · ${sceneSet.figures.length} figures · ${sceneSet.boxes.length} boxes · ${Object.keys(cameras).length} cameras`, "ok");
  } catch (error) {
    if (error instanceof ApiError && error.status === 401) {
      if (empty) showEmpty(empty, "Not signed in", "Run cineo open and open the bootstrap link.");
      return;
    }
    setStatus(errorMessage(error), "error");
    toast(errorMessage(error), "error");
  } finally {
    loading = false;
  }
}

async function writeSet(patch: Record<string, unknown>, label: string): Promise<void> {
  const pid = projectId();
  if (!pid) return;
  setStatus(`Saving · ${label}`);
  try {
    const answer = await api<PrevizRead>("/api/projects/previz/write", {
      method: "POST",
      body: JSON.stringify({
        project_ref: { project_id: pid },
        expected_revision: previzRevision,
        scene: sceneId,
        set: patch
      })
    });
    if (answer.ok === false) throw new Error(answer.message ?? answer.reason_code ?? "Set refused");
    toast(label, "ok");
    await load();
  } catch (error) {
    setStatus(errorMessage(error), "error");
    toast(errorMessage(error), "error");
  }
}

async function writeFigure(figure: Record<string, unknown>, quiet = false): Promise<void> {
  const pid = projectId();
  if (!pid) return;
  try {
    const answer = await api<PrevizRead>("/api/projects/previz/figure", {
      method: "POST",
      body: JSON.stringify({ project_ref: { project_id: pid }, scene: sceneId, figure })
    });
    if (answer.ok === false) throw new Error(answer.message ?? answer.reason_code ?? "Figure refused");
    if (!quiet) toast("Figure saved", "ok");
    selectedFigure = typeof figure.id === "string" ? figure.id : selectedFigure;
    await load();
  } catch (error) {
    setStatus(errorMessage(error), "error");
    toast(errorMessage(error), "error");
  }
}

async function writeCamera(camera: Record<string, unknown> | null): Promise<void> {
  const pid = projectId();
  if (!pid || !shotId) return;
  setStatus(camera ? "Saving camera…" : "Clearing camera…");
  try {
    const answer = await api<PrevizRead>("/api/projects/previz/camera", {
      method: "POST",
      body: JSON.stringify({
        project_ref: { project_id: pid },
        shot: shotId,
        camera,
        expected_revision: shotRevision
      })
    });
    if (answer.ok === false) throw new Error(answer.message ?? answer.reason_code ?? "Camera refused");
    toast(camera ? "Camera saved" : "Camera cleared", "ok");
    await load();
  } catch (error) {
    setStatus(errorMessage(error), "error");
    toast(errorMessage(error), "error");
  }
}

async function reviewProposal(proposal: string, action: "undo" | "dismiss"): Promise<void> {
  const pid = projectId();
  if (!pid) return;
  try {
    const answer = await api<PrevizRead>("/api/projects/previz/review", {
      method: "POST",
      body: JSON.stringify({ project_ref: { project_id: pid }, action, proposal })
    });
    if (answer.ok === false) throw new Error(answer.message ?? answer.reason_code ?? "Review refused");
    toast(action === "undo" ? "Change undone" : "Change dismissed", "ok");
    await load();
  } catch (error) {
    setStatus(errorMessage(error), "error");
    toast(errorMessage(error), "error");
  }
}

async function blockScene(): Promise<void> {
  const pid = projectId();
  if (!pid || !sceneId) return;
  setStatus("Blocking the scene…");
  try {
    const answer = await api<PrevizRead>("/api/projects/previz/block", {
      method: "POST",
      body: JSON.stringify({ project_ref: { project_id: pid }, scene: sceneId })
    });
    if (answer.ok === false) throw new Error(answer.message ?? answer.reason_code ?? "Block refused");
    toast("Scene blocked from script", "ok");
    await load();
  } catch (error) {
    setStatus(errorMessage(error), "error");
    toast(errorMessage(error), "error");
  }
}

export function initPreviz(): void {
  startEvents();
  initThree();
  document.getElementById("previz-scene")?.addEventListener("change", (event) => {
    sceneId = (event.target as HTMLSelectElement).value;
    selectedFigure = null;
    selectedBox = null;
    shotId = "";
    script = script ?? null;
    void load();
  });
  document.getElementById("previz-shot")?.addEventListener("change", (event) => {
    shotId = (event.target as HTMLSelectElement).value;
    renderCameraPanel();
    rebuild();
    if (mode === "camera") setMode("camera");
  });
  document.getElementById("previz-block")?.addEventListener("click", () => void blockScene());
  document.getElementById("previz-reload")?.addEventListener("click", () => void load());
  document.getElementById("previz-orbit")?.addEventListener("click", () => setMode("orbit"));
  document.getElementById("previz-camera-view")?.addEventListener("click", () => setMode(mode === "camera" ? "orbit" : "camera"));
  document.getElementById("previz-add-figure")?.addEventListener("click", () => {
    if (!sceneSet) return;
    const count = sceneSet.figures.length + 1;
    void writeFigure({ name: `Figure ${count}`, pos: [0, 0], yaw: 180, pose: "stand" });
  });
  document.getElementById("previz-add-box")?.addEventListener("click", () => {
    if (!sceneSet) return;
    const boxes = [...sceneSet.boxes, {
      name: "Box",
      pos: [0, 0.5, 0] as Vec3,
      size: [1, 1, 1] as Vec3,
      yaw: 0
    }];
    void writeSet({ boxes }, "Add box");
  });
  const refresh = debounce(() => void load(), 450);
  onEvent((event) => {
    if (["media.changed", "script.changed", "poll"].includes(event.type)) refresh();
  });
  void load();
}
