# JRPG Pixel Sprite Atlas (`assets/sprites`)

Deterministic, build-time-baked pixel-art atlas for Swarmoo's per-Project interactive JRPG map.

- **Format**: Tightly packed raw `BGRA8` (`[B, G, R, A]` per pixel, row-major) compressed with standard zlib (`flate2`, `Compression::best`).
- **Build pipeline**: `crates/swarmoo-gui/build.rs` bakes `jrpg_atlas.bgra.zlib` and byte-offset table `jrpg_atlas_layout.rs` straight into `OUT_DIR` (embedded via `include_bytes!`, zero runtime image generation, zero external file reads even from `CWD=/`).
- **Contents**:
  - 3 theme backdrops (`160×96`): `heroes_demon_lord` (`勇者打魔王`), `office` (`办公室模拟`), `classroom` (`上课教室`).
  - Human Super-Bot avatar (`24×24`, 2 animation frames, golden crown + shifting aura).
  - Bot avatars (`24×24`, 3 themes × 10 `BotState`s × 2 animation frames = 60 frames).
  - 4 flying message bubble particles (`16×16`): `chat`, `approval`, `blocker`, `deliverable`.
- **Snapshot artifact**: `jrpg_atlas.bgra.zlib` in this directory mirrors the deterministic `build.rs` output byte-for-byte.
