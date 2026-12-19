# Cloud resources

Hooks never auto-capture cloud resources. Register them explicitly with their
five locator fields and a non-shell `--delete-command` JSON argv array:

```sh
brot object register --type cloud \
  --provider gcp --account my-project --region us-central1 \
  --resource-type run.service --resource-id preview-api \
  --delete-command '["gcloud","run","services","delete","preview-api","--region","us-central1","--project","my-project"]'
```

## Security and trust rules

- **No credentials in commands:** `--delete-command` and `--check-command` (and
  check stdout/stderr up to 4096 bytes) are stored and shown verbatim in
  `brot object view <obj>` and `brot db export`. Never put tokens or secrets in argv.
- **`--check-command` is human-only from a terminal:** An agent cannot set or
  modify `--check-command` or `--check-timeout` (`BROT402`). The program must be
  an absolute path and exit `0` when present, `1` only when confirmed absent.
- **`brot` never runs `--delete-command`:** Cloud deletes are irreversible;
  never describe them as soft-deletable or restorable.

## Cleaning and verifying cloud objects

1. **Print the delete command:**
   ```sh
   brot object clean <obj> --dry-run
   brot object clean <obj>
   ```
   `object clean` prints the stored delete command (`outcome: printed`), runs no
   check command, and leaves status `active`.
2. **Execute (with user approval) and record:** After the resource is deleted,
   record completion:
   ```sh
   brot object mark-cleaned <obj> --note "deleted via gcloud"
   ```
   If a human configured `--check-command`, `mark-cleaned` runs it first: absent
   records `cleaned [verified gone]`; still present refuses with `BROT503`;
   timeout or unknown records `cleaned [not verifiable]`.

## See also

- `brot skill view blockers -o table` — `cloud-gone` checked blockers
- `brot skill view cleanup -o table` — general cleanup and refusal rules
- `brot object register --help` — full cloud registration flags
