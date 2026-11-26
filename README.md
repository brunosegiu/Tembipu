# Tembipu — 100% Pure Rust + WebAssembly Multi-Track Audio & Video Studio

**Tembipu** is a 100% pure **Rust + WebAssembly** client-side multi-track audio and optional synchronized camera recording web application built with **Cargo + Trunk** (`wasm-bindgen` + `web-sys`).

There is **zero `npm`**, **zero `node_modules`**, **zero `package.json`**, and **zero JavaScript/TypeScript source files**. It compiles directly from Rust into a static site deployable on **GitHub Pages** without custom `COOP`/`COEP` HTTP headers or `SharedArrayBuffer`.

---

## Architecture & Features

- **Zero-Dependency Pure Rust DSP Core (`wasm-dsp`):**
  - Multi-track Mono (`1` ch) and Stereo (`2` ch) 32-bit float PCM buffering with incremental multi-resolution min/max peak mipmap pyramids (`256`- and `4096`-sample blocks) for O(1) 60fps waveform zooming.
  - Precomputed in-place **Hann-windowed Radix-2 Cooley-Tukey FFT** spectrogram engine mapped onto a perceptual Mel frequency scale and 256-entry RGBA studio palette.
  - Sample-accurate positive/negative **Latency Offset (ms)** stereo mixer with Solo/Mute routing, per-track Volume, smooth $C^1$-continuous master soft-clipping (`[-1.0, 1.0]`), and **16-bit PCM Stereo RIFF `.wav`** encoding.
- **Pure Rust Web Audio, `AudioWorklet` & Camera Engine (`src/audio.rs`):**
  - Live device enumeration and hot-swapping (`MediaDevices::enumerate_devices`) for USB audio interfaces (e.g., iRig USB, Scarlett) and webcams.
  - Raw instrument audio capture (`echoCancellation: false`, `noiseSuppression: false`, `autoGainControl: false`).
  - Off-main-thread `AudioWorklet` PCM streaming into Rust `DspEngine` in Stereo (`L+R`), Mono Input 1 (`L`), or Mono Input 2 (`R`).
  - Drag-and-drop / file picker import for `.wav`, `.mp3`, and `.ogg` backing tracks decoded via `AudioContext::decode_audio_data()`.
  - Optional **Camera Sync** recording via `MediaRecorder`, synchronized take playback, and client-side **Video + Mixed Audio** export (`.webm`/`.mp4`).
- **60fps Split-Stereo HTML5 `<canvas>` UI in Rust (`src/canvas.rs` & `src/main.rs`):**
  - **Mono tracks** render a single `<canvas>` component inside the track row.
  - **Stereo tracks** render **two independent `<canvas>` UI components stacked vertically** inside the same track row—labeled **`L · Left`** (channel `0`) and **`R · Right`** (channel `1`)—with per-track **Waveform / Spectrogram** toggling.

---

## Project Structure

```text
Tembipu/
├── .github/workflows/deploy.yml   # Pure Rust + Trunk CI/CD for GitHub Pages
├── Cargo.toml                     # Workspace & root WASM app crate (tembipu)
├── Trunk.toml                     # Trunk dev server & static build configuration
├── index.html                     # Trunk HTML entry point
├── styles.css                     # Studio dark theme
├── src/
│   ├── main.rs                    # Rust UI controller, shortcuts & 60fps rAF loop
│   ├── state.rs                   # Studio state & track metadata
│   ├── audio.rs                   # Web Audio, AudioWorklet, file decode, camera & muxing
│   └── canvas.rs                  # Ruler & split L/R channel HTML5 Canvas components
└── wasm-dsp/
    ├── Cargo.toml                 # Zero-dependency pure Rust DSP library crate
    └── src/lib.rs                 # DspEngine (peaks, Radix-2 FFT, mixer, WAV, unit tests)
```

---

## Local Development & Build (Pure Rust + Trunk)

### Prerequisites
```bash
rustup target add wasm32-unknown-unknown
cargo install trunk
```

### 1. Run Native Rust DSP Unit Tests
```bash
cargo test -p wasm-dsp
```

### 2. Start Local Dev Server with Hot Reload
```bash
trunk serve --open
```
Serves the studio locally at `http://127.0.0.1:8080`.

### 3. Build Optimized Static Bundle for GitHub Pages
```bash
trunk build --release --public-url ./
```
Outputs the self-contained static site into `dist/`.
