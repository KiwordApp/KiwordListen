# Proposal

## Why

A person's voiceprint changes with the device, the capture channel and the
occasion: the same colleague sounds different on a laptop mic, a headset, a
phone dial-in, or through a meeting app's codec and noise suppression. Today
the gallery stores one running-mean centroid per person and model, and every
confirmed enrollment blends into it. After a few enrollments from different
conditions that centroid is a blurred average that matches none of them well,
and a sample from a new condition looks no different from a different person -
so automatic naming loses the person exactly when they switch devices.

## What Changes

- Replace the single centroid per person and model with a small bounded
  gallery of prototypes (up to 4 per person and model). Each prototype is a
  running summary of acoustically similar confirmed clusters, so one person
  can hold a near-mic, a headset and a far/loopback voiceprint side by side
  instead of averaging them into one.
- Assign each confirmed enrollment to the person's nearest prototype when it
  is close enough, and otherwise start a new prototype. When the gallery is
  full, the weakest prototype is replaced by the new sample, so the most
  recent condition stays representable.
- Weight each enrollment by the cluster's usable speech duration instead of
  counting every enrollment as one equal sample, so long clean clusters shape
  a prototype and short or overlapping ones barely move it.
- Keep the existing unconfirmed-guess rule at prototype level: a roster guess
  seeds at most one zero-weight prototype and never touches a confirmed one;
  a confirmed name replaces the seed outright.
- Match a cluster against every prototype and take each person's best
  prototype score, keeping the existing "single winner clears the threshold
  by the margin" gate at the person level. Threshold and margin values are
  unchanged.
- Keep retroactive association, same-person merging, the live naming tick and
  the stop-time sweep on the same matching and enrollment paths, with no
  visible behavior change to those flows.
- Store prototypes in a new additive table (`voice_profile_prototypes`).
  Existing single-centroid rows are left untouched and ignored - a clean
  upgrade: a person's voice is learned again on the next confirmed naming.

**Out of scope:** score normalization or cohort calibration, a "maybe this
person" candidate tier in the UI, guided/active enrollment prompts, negative
feedback from user corrections, near-side voiceprinting, embedding-model
changes, and capturing device or meeting-app metadata.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `listen-speaker-identity`: a person's profile becomes a bounded gallery of
  prototypes instead of one centroid. Enrollment is quality-weighted and
  assigned to the nearest prototype; matching takes each person's best
  prototype score; the guess/confirmation rules are scoped to prototypes.

## Impact

- Rust (`handy_core/src-tauri/src/listen/`): `voice/profiles.rs` (prototype
  gallery, nearest-prototype enrollment, quality weight, person-level
  matching), `storage.rs` (baseline schema: additive
  `voice_profile_prototypes` table), `storage/clusters.rs` (pass the cluster's
  usable speech duration into enrollment). No changes to diarization,
  capture, UIA naming or the session pipeline.
- Frontend: none. No new command or event and no `src/bindings.ts` change is
  expected.
- Data: one additive table; the old `voice_profiles` table is ignored.
- Privacy: unchanged - normalized vectors on-device only, never audio.
