# Cineo

<p align="center">
  <a href="previews/lighthouse-dusk.mp4">
    <img src="previews/lighthouse-dusk.png" width="640" alt="A lighthouse on a rocky shore at dusk under an orange sky" />
  </a>
</p>
<p align="center">
  <a href="previews/lighthouse-dusk.mp4">Watch the local Wan 2.2 test clip</a> · silent · 1.4 s
</p>

Cineo is the standalone local build of [Continuo](https://github.com/realartsbro/continuo):
one process serves the existing Python core, the MCP surface, and the browser
control room.

This repository is a hard fork. The upstream core lives in `core/` as a
documented snapshot; see [UPSTREAM.md](UPSTREAM.md) for the exact mapping. It is
a derivative work under the upstream MIT license.

## Thank you, Continuo

Cineo exists because of [Continuo](https://github.com/realartsbro/continuo),
created by [Arts Bro](https://github.com/realartsbro). The screenplay model, the
timeline algebra, the audio engine, the previz rules, the generation workflows
and most of what makes this app useful were designed and built there first.
Thank you for making it and for releasing it under the MIT license. Any bugs
here are Cineo's; the good ideas are Continuo's.

- [Original Continuo repository](https://github.com/realartsbro/continuo)
- [Upstream provenance and pinned commit](UPSTREAM.md)
- [Upstream MIT license](core/LICENSE)

## What it does

- Full Fountain editor with CodeMirror 6, revision-guarded saves, scene
  navigation, and page/line facts.
- Visual timeline editor with a canvas ruler and tracks, clip selection,
  drag-to-move, edge trim, split, delete, markers, zoom and cut switching.
- Audio mixing in the cut: waveforms, clip gain and fades, track gain, mute,
  solo, automatic ducking, and Web Audio audition at the mixed gain.
- Previz with Three.js: sets and figures, shot cameras and frustums, figure
  drag/pose/name editing, box editing, light and floor controls, block-scene
  from the script, camera-from-view, and agent proposal review.
- Local generation: Qwen-Image 2.1 in ComfyUI, plus Wan 2.2 TI2V 5B for silent
  video. MiniMax H3 needs more memory than this host has.
- Projects, approved folders, jobs, media, uploads, exports and delivery
  downloads, all served from one local process.

## Documentation

- [Install Cineo](INSTALL.md)
- [AI setup guide](AI-SETUP.md)

