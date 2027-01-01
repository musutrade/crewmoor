# CrewMoor Persisted Schema Versioning & Forward-Evolution Policy

This document specifies the explicit `schema_version` field and compatibility guarantees for CrewMoor's core persisted JSON/TOML documents:

- **`Config`** (`src/config.rs`, single-role launch configuration)
- **`Team`** (`src/team/model.rs`, `team.json` / generated `team.toml`)
- **`Record`** (`src/record.rs`, `record.json` launch ownership state)

## 1. Current Version & Backward Compatibility

- **`CURRENT_SCHEMA_VERSION = 1`** (`crewmoor::config::CURRENT_SCHEMA_VERSION`).
- All three structs declare:
  ```rust
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub schema_version: Option<u32>,
  ```
- **Reading legacy v1 artifacts**: Existing `config.json`, `team.json`, `team.toml`, and `record.json` files written prior to Issue #142 omit `schema_version` (`None`). CrewMoor treats `None` and `Some(1)` identically as schema v1.
- **Writing new records**: `Record::prepare` stamps `schema_version: Some(1)` on every newly created `record.json`; `Team` and `Config` preserve any caller-specified `Some(1)` or omit it when `None`.
- **Fail-closed forward protection**: `validate_schema_version(version, label)` runs in `Config::validate()`, `Team::validate_schema()`, and `Record::load()`. Any document carrying `schema_version: 0` or `schema_version > CURRENT_SCHEMA_VERSION` fails closed with an explicit error instead of silently misinterpreting future fields.

## 2. Evolution Rules

1. **Additive optional fields (stay on v1)**:
   - New optional fields MUST use `#[serde(default, skip_serializing_if = "Option::is_none")]` (or a safe boolean default) and preserve exact semantics when absent.
   - Older v1 files remain 100% readable without migration.
2. **Breaking semantic or structural changes (bump to v2+)**:
   - Changing required field meanings, removing fields, or changing state-machine invariants MUST increment `CURRENT_SCHEMA_VERSION`.
   - Newer CrewMoor binaries may include an explicit read-adapter for `(v1 -> v2)` while older binaries fail closed on `schema_version: 2` via `validate_schema_version`.
   - Persisted state transitions never silently downgrade a higher `schema_version` on disk.
