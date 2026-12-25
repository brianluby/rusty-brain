# Tasks

## 1. Complete portable reads

- [x] 1.1 Add a failing `rusty-brain` binary test with 1,501 IDs, a filter match beyond the first 1,000, another namespace and an over-frame record. Assert exact membership, order and untruncated bytes in JSON, Markdown and metadata-only CSV as applicable.
- [x] 1.2 Implement the scoped read-only snapshot iterator in `rb-store`. Interleave a real WAL writer between reads and assert that rows, disputed status and relations all describe one cut, including an empty namespace and a missing database error.
- [x] 1.3 Route export before daemon startup, stream portable formats and propagate output errors. Verify offline CLI behavior, existing planted-secret coverage, wrong-source rejection and the documented filtered export example.

## 2. Versioned snapshot

- [x] 2.1 Add a schema inventory and typed v2 round-trip fixture covering migrations, original metadata, restrictions, links, anchor observations, vector presence, reviews, receipts, tombstones and renamed rows. Prove an unknown authoritative field or unrepresentable cross-scope relationship fails closed.
- [x] 2.2 Stream scoped sections and independent counts from the pinned transaction. Verify the shared decoder rejects altered bytes, truncation, missing/duplicate sections, wrong scope, trailing bytes and mismatched counts or model markers before publication.
- [x] 2.3 Document recovery vs portable scope and sensitive data in the architecture and threat model. Check stored post-scrub values, absence of unrelated data and private permissions on real output.

## 3. Publication and compatibility

- [x] 3.1 Fault-inject staged write, validation, sync, collision and prune errors. Implement no-clobber publication and locked scoped rotation; assert preservation of the last valid copy and separate reporting of post-publication failure.
- [x] 3.2 Exercise zero, omitted and positive retention, clock ties, simultaneous runs, temporary files, symlinks, legacy files, two stores including a copy with the same site ID, formats and namespaces. Force concurrent backups across a write and ensure retention one cannot regress the recovery point. Check listing and rotation never misclassify, follow or remove unrelated entries.
- [x] 3.3 Update CLI help, README and JSON reports; verify `backup`, `backup --list` and `backup --retention 1` in a disposable store. Release v2 as default only with its recovery reader and a passing cross-store restart drill.
- [x] 3.4 Record elapsed time, peak memory, artifact size and WAL growth on a bounded offline fixture in the milestone evidence. Confirm data volume is not buffered in full and no model/provider starts.
