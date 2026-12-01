# AI setup guide

This file is the complete install and configuration guide for an AI agent setting
up Cineo on a Linux machine. Follow it top to bottom. Do not skip the checks.

Cineo is a local web app. It serves the browser control room, the API and the MCP
server from one process, and talks to a local ComfyUI for image and video
generation. Nothing is sent to a cloud service.

## Tested reference machine

| Item | Value |
|---|---|
| OS | Linux x86_64 |
| GPU | NVIDIA RTX 3060, 12 GB VRAM |
| RAM | 32 GB |
| Python | 3.14.9 (3.11+ supported by `pyproject.toml`) |
| ComfyUI | 0.44.0 |
| Cineo | 0.17.0 |
| Image model | Qwen-Image 2.1 |
| Video model | Wan 2.2 TI2V 5B, Q8 GGUF, silent |

Qwen-Image 2.1 images and Wan 2.2 5B video both run on this machine. MiniMax H3
does **not**: the smallest documented H3 set is about 41 GB of weights, which
does not fit 12 GB VRAM. Do not download H3 for this setup.

## 1. System packages

Ubuntu/Debian:

```sh
sudo apt-get update
sudo apt-get install -y \
  git curl unzip ffmpeg python3 python3-venv python3-pip build-essential
```

Verify:

```sh
ffmpeg -version | head -n 1
ffprobe -version | head -n 1
python3 --version
nvidia-smi
```

`nvidia-smi` must show the GPU and driver. Install the NVIDIA driver first if it
does not. PyTorch wheels include the CUDA runtime; the host needs the driver.

Disk space: reserve at least **60 GB** for the app, ComfyUI, the Qwen set and the
Wan set.

## 2. Clone Cineo and create the Python environment

Pick paths. This guide uses:

```sh
export CINEO_ROOT="$HOME/Cineo"
export COMFY_ROOT="$HOME/ComfyUI"
export CINEO_HOME="$HOME/.cineo"
```

Clone and install:

```sh
git clone https://github.com/EternalNooblet/Cineo.git "$CINEO_ROOT"
cd "$CINEO_ROOT"
```

Install `uv` if it is missing:

```sh
command -v uv >/dev/null || curl -LsSf https://astral.sh/uv/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
```

Create the environment and install Cineo:

```sh
uv venv .venv
uv pip install --python .venv/bin/python -e .
```

Verify the CLI:

```sh
.venv/bin/cineo version
```

Expected: `Cineo 0.6.0` and the pinned upstream Continuo version.

## 3. Build the web app with project-local Bun

Cineo uses Bun only, installed inside the repository. Do not use a global npm or
npx.

```sh
cd "$CINEO_ROOT"
export BUN_INSTALL="$CINEO_ROOT/.bun"
curl -fsSL https://bun.sh/install.sh | bash -s -- bun-v1.4.5
export PATH="$CINEO_ROOT/.bun/bin:$PATH"
bun --version
```

Install, check and build:

```sh
cd "$CINEO_ROOT/web"
BUN_INSTALL_CACHE_DIR="$CINEO_ROOT/.bun/cache" "$CINEO_ROOT/.bun/bin/bun" install
BUN_INSTALL_CACHE_DIR="$CINEO_ROOT/.bun/cache" "$CINEO_ROOT/.bun/bin/bun" run check
BUN_INSTALL_CACHE_DIR="$CINEO_ROOT/.bun/cache" "$CINEO_ROOT/.bun/bin/bun" run build
```

Expected: `0 errors`, then a build with 11 pages under `web/dist/`.

Cineo serves `web/dist/`. Rebuild after any change under `web/`.

## 4. Install ComfyUI

Cineo does not bundle ComfyUI.

```sh
git clone https://github.com/comfyanonymous/ComfyUI.git "$COMFY_ROOT"
cd "$COMFY_ROOT"
```

Cineo 0.6.0 was tested with ComfyUI **0.44.0**. Qwen-Image 2.1 requires at least
**0.37.0**, and the current Qwen workflows need **0.40.0 or newer**. Use 0.44.0
if the tag exists; otherwise use the latest stable at or above 0.40.0.

```sh
git checkout v0.44.0
python3 -m venv .venv
.venv/bin/pip install --upgrade pip wheel
```

Install PyTorch. The reference machine used CUDA 13.0 wheels
(`torch 2.14.1+cu130`). Change `cu130` to the CUDA build that matches the driver
if needed.

```sh
.venv/bin/pip install torch torchvision torchaudio \
  --index-url https://download.pytorch.org/whl/cu130
.venv/bin/pip install -r requirements.txt
```

Verify CUDA from ComfyUI's environment:

```sh
.venv/bin/python - <<'PY'
import torch
print("torch", torch.__version__)
print("cuda", torch.cuda.is_available())
print(torch.cuda.get_device_name(0) if torch.cuda.is_available() else "no GPU")
PY
```

`cuda True` is required for a usable install.

### 4.1 ComfyUI-GGUF

Wan uses `UnetLoaderGGUF`. Install the loader:

```sh
cd "$COMFY_ROOT"
git clone https://github.com/city96/ComfyUI-GGUF.git custom_nodes/comfyui-gguf
.venv/bin/pip install -r custom_nodes/comfyui-gguf/requirements.txt
```

Do not install extra node packs unless the node check in step 6 reports a
missing class. Qwen-Image 2.1, `ComfySwitchNode`, `BatchImagesNode`,
`TextGenerate`, `PreviewAny` and the video nodes used by Cineo are native
ComfyUI nodes in 0.44.0.

## 5. Download the model files

All paths below are under `$COMFY_ROOT/models/`.

### 5.1 Qwen-Image 2.1 (image generation)

| Folder | Exact filename | Bytes | SHA-256 |
|---|---|---:|---|
| `diffusion_models` | `qwen_image_2.1_int8_convrot.safetensors` | 7,256,783,064 | `cb74113cb03faecd79611b01fd7fd642f0aa60d6f0b95086abee214d75eaa57d` |
| `text_encoders` | `qwen3vl_8b_int8_convrot.safetensors` | 9,350,798,360 | `8bfd0f6e12abf2d2d697ecc888e5e90b0d6741d6708f05799f53afa560452e8f` |
| `vae` | `qwen_image_2.1_vae_bf16.safetensors` | 675,509,688 | `bb21f7473051e1ac368515dd3f2e15cd44d7a11748ee8823e1ddca3e4876b7c9` |
| `loras` | `p_qwen_image_2.1_8step_v0.1.safetensors` | 335,606,104 | `f0865d68b02511a3a0ed232d9d1aa99cac3a94166f574b38bcbab1a7a297bb15` |

```sh
cd "$COMFY_ROOT/models"
mkdir -p diffusion_models text_encoders vae loras

curl -fL --retry 3 -C - \
  -o diffusion_models/qwen_image_2.1_int8_convrot.safetensors \
  https://huggingface.co/Comfy-Org/Qwen-Image-2.1/resolve/0217efd1d9c9452e84f6448903d6e21bfa171ffd/diffusion_models/qwen_image_2.1_int8_convrot.safetensors

curl -fL --retry 3 -C - \
  -o text_encoders/qwen3vl_8b_int8_convrot.safetensors \
  https://huggingface.co/Comfy-Org/Qwen3-VL/resolve/02f0d3eefb59528799653d16735818801177ef1f/text_encoders/qwen3vl_8b_int8_convrot.safetensors

curl -fL --retry 3 -C - \
  -o vae/qwen_image_2.1_vae_bf16.safetensors \
  https://huggingface.co/Comfy-Org/Qwen-Image-2.1/resolve/0217efd1d9c9452e84f6448903d6e21bfa171ffd/vae/qwen_image_2.1_vae_bf16.safetensors

curl -fL --retry 3 -C - \
  -o loras/p_qwen_image_2.1_8step_v0.1.safetensors \
  https://huggingface.co/PrunaAI/Pruna-Q-Image-2.1/resolve/a14dab44ffc64a0a84fe87960c8d0e3aaad3aaea/p_q_image_2.1_8step_v0.1.safetensors
```

The Pruna download is named `p_q_image_2.1_8step_v0.1.safetensors` upstream. It
**must** be saved as `p_qwen_image_2.1_8step_v0.1.safetensors`; the command above
does that.

The Qwen prompt enhancer is optional and off by default. The base image path
above works without it.

Verify:

```sh
cd "$COMFY_ROOT/models"
sha256sum \
  diffusion_models/qwen_image_2.1_int8_convrot.safetensors \
  text_encoders/qwen3vl_8b_int8_convrot.safetensors \
  vae/qwen_image_2.1_vae_bf16.safetensors \
  loras/p_qwen_image_2.1_8step_v0.1.safetensors
```

The four hashes must match the table.

Qwen-Image 2.1 is released under the **Qwen Research License** (non-commercial
terms). Review it before use.

### 5.2 Wan 2.2 TI2V 5B (video generation, silent)

| Folder | Exact filename | Size | SHA-256 |
|---|---|---:|---|
| `diffusion_models` | `Wan2.2-TI2V-5B-Q8_0.gguf` | 5,400,179,040 B | `57bece983817ab2f957546683bb670f13be7d99022d45674840cd999a050ea8f` |
| `text_encoders` | `umt5_xxl_fp8_e4m3fn_scaled.safetensors` | about 6.27 GB | not pinned here |
| `vae` | `Wan2.2_VAE.safetensors` | about 1.41 GB | `e40321bd36b9709991dae2530eb4ac303dd168276980d3e9bc4b6e2b75fed156` |

```sh
cd "$COMFY_ROOT/models"

curl -fL --retry 3 -C - \
  -o diffusion_models/Wan2.2-TI2V-5B-Q8_0.gguf \
  https://huggingface.co/QuantStack/Wan2.2-TI2V-5B-GGUF/resolve/main/Wan2.2-TI2V-5B-Q8_0.gguf

curl -fL --retry 3 -C - \
  -o text_encoders/umt5_xxl_fp8_e4m3fn_scaled.safetensors \
  https://huggingface.co/Comfy-Org/Wan_2.2_ComfyUI_Repackaged/resolve/main/split_files/text_encoders/umt5_xxl_fp8_e4m3fn_scaled.safetensors

curl -fL --retry 3 -C - \
  -o vae/Wan2.2_VAE.safetensors \
  https://huggingface.co/Comfy-Org/Wan-2.2/resolve/main/split_files/vae/wan2.2_vae.safetensors
```

The VAE is downloaded as `wan2.2_vae.safetensors` upstream but saved here as
`Wan2.2_VAE.safetensors`. Cineo's Wan graph uses that exact name.

Verify the two pinned files:

```sh
cd "$COMFY_ROOT/models"
sha256sum \
  diffusion_models/Wan2.2-TI2V-5B-Q8_0.gguf \
  vae/Wan2.2_VAE.safetensors
```

Wan 2.2 is Apache-2.0. It produces **silent** video. There is no audio track.

### 5.3 Optional: speech detector for automatic ducking

Audio mixing works without this; only **Duck music** needs it. Cineo pins Silero
VAD 6.2 (MIT).

```sh
mkdir -p "$CINEO_HOME/hermes/film-suite/engines/silero-vad"
curl -fL --retry 3 \
  -o "$CINEO_HOME/hermes/film-suite/engines/silero-vad/silero_vad.onnx" \
  https://huggingface.co/tphakala/silero-vad/resolve/main/silero_vad.onnx
sha256sum "$CINEO_HOME/hermes/film-suite/engines/silero-vad/silero_vad.onnx"
```

Expected hash:
`1a153a22f4509e292a94e67d6f9b85e8deb25b4988682b7e174c65279d8788e3`.

Install the CPU runtime into Cineo's environment:

```sh
cd "$CINEO_ROOT"
uv pip install --python .venv/bin/python onnxruntime
```

## 6. Start ComfyUI and verify its nodes

Start ComfyUI on loopback only:

```sh
cd "$COMFY_ROOT"
mkdir -p "$CINEO_HOME/logs"
nohup .venv/bin/python main.py --listen 127.0.0.1 --port 8188 \
  > "$CINEO_HOME/logs/comfyui.log" 2>&1 &
```

Wait for it:

```sh
until curl -fsS http://127.0.0.1:8188/system_stats >/dev/null; do sleep 2; done
curl -s http://127.0.0.1:8188/system_stats | head -c 300
```

Check every node class Cineo needs:

```sh
"$CINEO_ROOT/.venv/bin/python" - <<'PY'
import json
import urllib.request

required = {
    # Qwen-Image 2.1 create/edit
    "UNETLoader", "CLIPLoader", "VAELoader", "LoraLoaderModelOnly",
    "TextEncodeQwenImage21", "QwenImage21Cache", "ResolutionSelector",
    "KSampler", "VAEDecode", "PreviewImage",
    "ComfySwitchNode", "BatchImagesNode", "TextGenerate", "PreviewAny",
    "RegexReplace",
    # Wan 2.2 5B
    "UnetLoaderGGUF", "EmptyHunyuanLatentVideo", "ModelSamplingSD3",
    "CreateVideo", "SaveVideo",
}
info = json.load(urllib.request.urlopen("http://127.0.0.1:8188/object_info", timeout=30))
missing = sorted(required - set(info))
print("missing:", missing)
if missing:
    raise SystemExit("Install the missing nodes before continuing")
print("all required nodes are present")
PY
```

If `TextEncodeQwenImage21` or `QwenImage21Cache` is missing, ComfyUI is too old.
If `UnetLoaderGGUF` is missing, the ComfyUI-GGUF install failed.

Check that ComfyUI sees the model files by name:

```sh
curl -s http://127.0.0.1:8188/object_info/UNETLoader | grep -o 'qwen_image_2.1_int8_convrot.safetensors' | head -n 1
curl -s http://127.0.0.1:8188/object_info/UnetLoaderGGUF | grep -o 'Wan2.2-TI2V-5B-Q8_0.gguf' | head -n 1
curl -s http://127.0.0.1:8188/object_info/CLIPLoader | grep -o 'qwen3vl_8b_int8_convrot.safetensors' | head -n 1
curl -s http://127.0.0.1:8188/object_info/VAELoader | grep -o 'qwen_image_2.1_vae_bf16.safetensors' | head -n 1
```

All four commands must print a filename.

## 7. Configure and start Cineo

Cineo needs to know where ComfyUI is. Use environment variables; they override
the config file and avoid stale settings.

```sh
cd "$CINEO_ROOT"
export CINEO_HOME="$HOME/.cineo"
export FILM_SUITE_COMFY_URL="http://127.0.0.1:8188"
export FILM_SUITE_COMFY_ROOT="$COMFY_ROOT"
mkdir -p "$CINEO_HOME/logs"
```

Start it:

```sh
nohup .venv/bin/cineo serve --host 127.0.0.1 --port 8765 \
  > "$CINEO_HOME/logs/cineo.log" 2>&1 &
```

The first start prints a one-time sign-in link:

```sh
grep -m1 'Open:' "$CINEO_HOME/logs/cineo.log"
```

Open that URL in a browser on the same machine, or forward it over SSH. The link
is single use. Create a fresh one at any time:

```sh
.venv/bin/cineo open
```

Run the built-in checks:

```sh
.venv/bin/cineo doctor
```

Every line must say `PASS` except `ComfyUI` which may be `WARN` only if ComfyUI
is intentionally stopped. With ComfyUI running, it must say `PASS`.

Check the HTTP health surface:

```sh
curl -s http://127.0.0.1:8765/api/health | .venv/bin/python -m json.tool
```

Required values:

- `"ok": true`
- `"comfy": {"configured": true, "reachable": true, ...}`
- `"mcp": {"enabled": true, ...}`

## 8. First project and folder

Cineo only reads project folders the artist approved. Create one outside
`CINEO_HOME`:

```sh
mkdir -p "$HOME/Films"
.venv/bin/cineo folders add "$HOME/Films"
.venv/bin/cineo folders list
```

In the browser:

1. Sign in with the bootstrap link.
2. Open **Projects**.
3. Create a project inside `$HOME/Films`.
4. Open **Generate**.

The Qwen-Image 2.1 target should show a ready state. The Wan target shows
`ready` when ComfyUI is reachable and `offline` otherwise.

Generate one image first. Then generate one Wan clip. The first Wan run takes
about 35 seconds on the reference machine at 640×384, 33 frames and 10 steps.

## 9. MCP / agent configuration

Cineo exposes an MCP endpoint at `/mcp` with bearer auth. Print the OpenCode
config block:

```sh
cd "$CINEO_ROOT"
export CINEO_TOKEN="$(.venv/bin/cineo token)"
.venv/bin/cineo mcp-config
```

Merge the printed `mcp.servers.cineo` object into the OpenCode config. The
Authorization header uses `{env:CINEO_TOKEN}`, so OpenCode must run with the same
`CINEO_TOKEN` value.

Skills live in `core/skills/`. Either point OpenCode's `skills` setting at the
absolute path:

```json
{
  "skills": ["/home/you/Cineo/core/skills"]
}
```

Or copy the skill directories into the OpenCode skills folder.

Verify from OpenCode:

```sh
opencode mcp list
```

`cineo` must report connected. OpenCode shows Cineo tools with the `cineo_`
prefix.

## 10. Tests and browser QA

Run the Python suite:

```sh
cd "$CINEO_ROOT"
.venv/bin/python -m pytest tests -q
```

Expected on the reference machine: `44 passed`.

Browser tests need Playwright and a Chrome build with H.264/AAC. The bundled
Chromium lacks those codecs.

```sh
cd "$CINEO_ROOT"
./scripts/install-playwright.sh
.venv/bin/python -m pytest tests/test_browser.py -q
```

The installer supports Linux x86_64 only. It installs Chrome for Testing under
`.playwright-browsers/chrome-linux64/chrome` and verifies H.264, AAC and VP9.

## 11. Optional: run as user services

Manual `nohup` commands are enough for a test machine. For a persistent install,
use systemd user units.

Create `~/.config/systemd/user/comfyui.service`:

```ini
[Unit]
Description=ComfyUI for Cineo
After=network.target

[Service]
WorkingDirectory=%h/ComfyUI
ExecStart=%h/ComfyUI/.venv/bin/python main.py --listen 127.0.0.1 --port 8188
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
```

Create `~/.config/systemd/user/cineo.service`:

```ini
[Unit]
Description=Cineo local film studio
After=network.target comfyui.service
Wants=comfyui.service

[Service]
WorkingDirectory=%h/Cineo
Environment=CINEO_HOME=%h/.cineo
Environment=FILM_SUITE_COMFY_URL=http://127.0.0.1:8188
Environment=FILM_SUITE_COMFY_ROOT=%h/ComfyUI
ExecStart=%h/Cineo/.venv/bin/cineo serve --host 127.0.0.1 --port 8765
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
```

Enable them:

```sh
systemctl --user daemon-reload
systemctl --user enable --now comfyui cineo
systemctl --user status comfyui cineo
```

If the units cannot see a GPU or the home directory, enable lingering:

```sh
sudo loginctl enable-linger "$USER"
```

## 12. Troubleshooting

| Symptom | Cause | Fix |
|---|---|---|
| `ComfyUI: no answer` | ComfyUI stopped or wrong URL | Start it; check `FILM_SUITE_COMFY_URL` |
| Qwen variant not ready | Model missing or wrong folder | Compare exact filenames and `FILM_SUITE_COMFY_ROOT` |
| `TextEncodeQwenImage21` missing | ComfyUI older than 0.37/0.40 | Upgrade ComfyUI |
| `UnetLoaderGGUF` missing | ComfyUI-GGUF not installed | Install the pack and its requirements |
| Wan model not listed | GGUF is not in `models/diffusion_models` | Move it there; restart ComfyUI |
| Image 404 or blank | Qwen VAE or text encoder mismatch | Check the exact names and hashes |
| Wan job ends `failed` | ComfyUI refused the graph | Read `$CINEO_HOME/logs/comfyui.log` |
| `ducking is off` notice | Silero VAD or onnxruntime missing | Install the optional detector in 5.3 |
| Browser test cannot play MP4 | Chrome without H.264/AAC | Run `scripts/install-playwright.sh` |
| Sign-in link invalid | Bootstrap links are single use | Run `cineo open` |
| `port 8765` in use | Another Cineo instance | `cineo doctor`; stop the old process or change the port |
| `revision_required` or conflict | A stale editor write | Reload the page and reapply the change |

## Safety and limits

- Cineo binds to loopback only. Do not expose it through a public reverse proxy.
- The bearer token in `CINEO_HOME/runtime/token` is a secret. Keep it at mode
  `0600`.
- Project folders must be approved explicitly with `cineo folders add`.
- Qwen-Image 2.1 uses the Qwen Research License; check its terms before
  commercial use.
- Wan 2.2 produces silent video. H3 audio/video is not part of this setup.
- ComfyUI and Cineo both need the project disk; generated media can grow quickly.
