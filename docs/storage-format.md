# Storage Format & Encryption

## Directory Layout

```text
<dir>/
  <run_dir>/                  # BLAKE3 keyed hash of "{project}/{id}" (encrypted) or "{project}__{id}" (plaintext)
    meta.enc                  # Encrypted (or plaintext) JSON: project, id, config, tags, created_ms
    summary.enc               # Latest summary metrics (atomic tmp + rename)
    events/
      r0000_a0001.bin         # Rank 0, attempt 1 (single writer, append-only)
      r0000_a0002.bin         # Rank 0, attempt 2 (after preemption/resume)
      w_actor0_a0001.bin      # Custom worker shard (RL / Ray / Pipeline Parallel)
    sys/
      node01_a0001.bin        # Per-node hardware telemetry (written by local_rank 0)
    media/
      0001000_a8f3c1.enc      # Immutable media blob (PNG/JPG/WAV/text)
```

## Binary Stream Format (`.bin`)

### File Header (29 bytes)
Written once when a shard file is created:

```text
[0..4]   magic      = b"TRK1"
[4]      flags      = 0x01 if XChaCha20-Poly1305 encrypted, 0x00 if plaintext + CRC32C
[5..29]  file_salt  = 24 random bytes (CSPRNG)
```

### Framed Records
Each record has a monotonically increasing sequence number `seq = 0, 1, 2, ...` within its file:

- **Encrypted (`flags = 0x01`)**:
  ```text
  [u32 ct_len][ciphertext || 16-byte Poly1305 tag]
  ```
  - Per-file key: `file_key = blake3::keyed_hash(master_key, file_salt)`
  - Nonce (24 bytes): `file_salt[0..16] || seq.to_le_bytes()`
  - Associated Data (AAD): `file_salt || seq.to_le_bytes() || ct_len.to_le_bytes()`

- **Plaintext (`flags = 0x00`)**:
  ```text
  [u32 payload_len][u32 crc32c][payload]
  ```

### Record Payload Types
First byte of decrypted payload is `record_type`:

1. `0x01` **DefineMetric**: `metric_id: u32`, `name_len: u16`, `name: [u8]`
   Interns metric names once per shard file so scalar batches only write 4-byte IDs.
2. `0x02` **ScalarBatch**: `step: u64`, `wall_ms: u64`, `count: u16`, `[(metric_id: u32, value: f64); count]`
3. `0x03` **MediaRef**: `step: u64`, `wall_ms: u64`, `metric_id: u32`, `mime_len: u16`, `mime: [u8]`, `path_len: u16`, `rel_path: [u8]`
4. `0x04` **SystemSample**: `wall_ms: u64`, `cpu_pct: f32`, `ram_mb: u32`, `gpu_count: u8`, `[(idx: u8, util: u8, mem_used_mb: u32, mem_total_mb: u32, temp_c: u8, power_w: u16); gpu_count]`
5. `0x05` **Lifecycle**: `wall_ms: u64`, `state: u8` (`0=Started`, `1=Preempted`, `2=Finished`, `3=Crashed`)

## Crash Resilience
If a job is `SIGKILL`'d or OOM-killed mid-write, the trailing partial frame fails Poly1305 authentication (or CRC32C in plaintext mode). The reader stops cleanly at the last valid byte offset and never corrupts prior data.

## Key Management
- Generate a 32-byte key: `openssl rand -hex 32 > ~/.tinytrack.key && chmod 600 ~/.tinytrack.key`
- Configure via `TINYTRACK_KEY_FILE=/path/to/key` or `TINYTRACK_KEY=<64-hex-chars>`.
- **Never pass keys as CLI arguments** (visible in `ps aux`).
- If no key is provided, `tinytrack` falls back to plaintext mode (`flags = 0x00`) so local scratch runs work with zero setup.
