# JRPG Pixel Sprite Atlas (`assets/sprites`)

Dragon Quest 16-bit pixel-art atlas generated with Nano Banana and baked into Swarmoo's self-contained binary.

- **Format**: Tightly packed raw `BGRA8` (`[B, G, R, A]` per pixel, row-major) compressed with standard zlib (`level=9`) into `jrpg_atlas.bgra.zlib` with byte-offset layout table `jrpg_atlas_layout.rs`.
- **Build pipeline**: `scripts/bake_jrpg_atlas.py` processes Nano Banana master sheets (aspect-preserving diorama crop, flood-fill `#FF00FF` chroma-key removal, despill, crisp binary alpha, and 1px `#141428` Dragon Quest pixel outlines) into `jrpg_atlas.bgra.zlib` + `jrpg_atlas_layout.rs`. `crates/swarmoo-gui/build.rs` copies both files into `OUT_DIR` for `include_bytes!` embedding (zero runtime disk reads, works from `CWD=/`).
- **Contents**:
  - 3 Dragon Quest pixel-art theme backdrops (`480×200`): `heroes_demon_lord` (`勇者打魔王`), `office` (`办公室模拟`), `classroom` (`上课教室`).
  - Human Hero King Super-Bot avatar (`48×48`, 2 animated frames).
  - Theme party Bot avatars (`48×48`, 3 themes × 10 `BotState`s × 2 animated frames = 60 frames).
  - 10 Dragon Quest state expression icons (`32×32`): `Idle` (Blue Slime), `Thinking` (Lightbulb), `Coding` (Sword & Wrench), `Running` (Winged Haste Flame), `Communicating` (Speech Bubble), `Reviewing` (Magnifying Lens), `WaitingHuman` (Alert `!`), `Done` (Victory Crown), `Error` (Storm Cloud), `Sleeping` (Crescent Moon & `Zzz`).
  - 4 Dragon Quest flying message bubbles (`28×28`): `chat`, `approval`, `blocker`, `deliverable`.
