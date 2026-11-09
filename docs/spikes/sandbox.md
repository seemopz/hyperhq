# Spike: per-run sandbox on Debian 13 (M0 Task 0.2)

Status: **feasible** (2026-11-09, Debian 13 VM, kernel 6.12 cloud, bubblewrap 0.12.0,
`kernel.apparmor_restrict_unprivileged_userns` absent). The first run found two faults, both fixed:

- `RestrictSUIDSGID=yes` breaks bwrap: systemd then answers every `openat2` with `ENOSYS`
  (`src/shared/seccomp-util.c`), and bwrap 0.12 fails with `Can't open source /usr: Function not
  implemented` instead of falling back. It was in the worker unit, so every sandboxed run would
  have failed; it is gone from the unit and the check. `NoNewPrivileges=yes` still makes setuid
  bits useless inside the unit.
- The check's scratch folder lived under `/tmp`, which `PrivateTmp=yes` hides, so the unit died
  with `226/NAMESPACE` before bwrap started. It now lives under `/var/lib`, like real task folders.

## How to run

```sh
sudo sh ops/spikes/sandbox-check.sh <unprivileged-test-user>
```

It prints the relevant kernel knobs, the bubblewrap version, then starts `bwrap` as the given user inside a transient systemd unit with the hardening planned for the worker unit, and checks that the run can write its task folder but cannot see `/var/lib`. Exit 0 = feasible. It removes its scratch folder; the transient unit is collected automatically.

## What is known without the host

- **bubblewrap on trixie** is 0.12.0 (security update DSA-6472-1, symlink-traversal escape fixed). 0.12 no longer supports running as setuid root, so it relies entirely on **unprivileged user namespaces**.
- **Kernel knob:** Debian's `kernel.unprivileged_userns_clone` has been on by default since Debian 11, and the bubblewrap package ships `/usr/lib/sysctl.d/50-bubblewrap.conf` enabling it.
- **AppArmor:** an AppArmor upload in trixie started mediating unprivileged user namespace creation for confined profiles. Unconfined processes (a systemd service without an AppArmor profile) should not be affected, but this is exactly what the check must confirm. If `kernel.apparmor_restrict_unprivileged_userns` is `1`, HyperHQ needs a small AppArmor profile for `bwrap` granting `userns`, shipped in `ops/`.
- **systemd unit properties that break bwrap** (from systemd.exec(5) and bubblewrap's documentation): `RestrictNamespaces=` (blocks `CLONE_NEWUSER` etc.), `RestrictSUIDSGID=` (found on the host, see Status), `PrivateUsers=` (nested user namespaces lose the mapping needed), a `SystemCallFilter=` that drops `unshare`, `clone3`, `mount`, `pivot_root` or `setns`, and — needs verification on the host — `ProtectKernelTunables=`/`ProtectControlGroups=`, whose read-only overmounts on `/proc` and `/sys` make the kernel refuse a fresh `/proc` mount inside a user namespace (the same failure bwrap shows inside Docker). The worker unit leaves all of these out; the check script uses the unit's exact properties.
- **Signals:** bwrap does not forward signals. HyperHQ therefore runs bwrap without `--new-session`, so the CLI stays in the process group the supervisor sends SIGINT to (needs verification on the host). `NoNewPrivileges=yes`, an empty `CapabilityBoundingSet=` and `ProtectSystem=strict` are compatible (bwrap acquires its capabilities inside the new user namespace).
- `ProtectProc=invisible` on the unit is compatible because bwrap mounts a fresh `/proc` for the new PID namespace.

## Fallback (decided)

If user namespaces are unavailable on a host, the company setting `sandbox = "off"` runs agents without bwrap under the company's OS user. This is never silent: `/health` reports `sandbox: off` per company and the UI shows it on every run.

## Sources

- [Debian DSA-6472-1 bubblewrap](https://linuxsecurity.com/advisories/debian/debian-dsa-6472-1-bubblewrap)
- [bubblewrap README.Debian (stable-security)](https://metadata.security.debian.org/changelogs/main/b/bubblewrap/stable-security_README.Debian)
- [torbrowser-launcher commit on trixie AppArmor userns mediation](https://gitlab.torproject.org/tpo/applications/torbrowser-launcher/-/commit/692e28a11b8f99b752063287a537e62af98b87b9)
