#!/usr/bin/env python3
"""Build the delta update assets for one release asset.

Writes delta-manifest.json (schema 1, shared fleet format)
and, when a usable previous installer exists, a bsdiff
delta from it to the new asset. The previous installer is
the one currently published for this version (same-version
patch) or, failing that, the newest older release's asset
for the same platform -- that is the file updaters still
have in their cache. The delta is verified by
reconstructing the new asset and checking its SHA-256
before anything is written; a delta that does not verify,
or is not smaller than the full asset, produces a
manifest with no deltas (updaters then download in full)
rather than a broken delta.

Needs: pip install bsdiff4, and the gh CLI authenticated
(GH_TOKEN in CI) when --repo is used to fetch the previous
asset. --previous FILE skips the fetch.
"""

import argparse
import fnmatch
import hashlib
import json
import os
import subprocess
import sys
import tempfile


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def gh_json(args):
    out = subprocess.run(
        ["gh"] + args, capture_output=True, text=True, check=True
    )
    return json.loads(out.stdout)


def fetch_previous(repo, version, pattern, new_sha, tmp):
    """Download the previous published asset matching pattern.

    Returns (path, manifest_or_None). The manifest is the
    delta-manifest.json already on the target release, if
    any, so other platforms' entries survive a merge.
    """
    releases = gh_json(
        ["api", f"repos/{repo}/releases?per_page=10"]
    )
    target_tag = "v" + version.lstrip("v")
    # Target release first (same-version patch), then the
    # rest newest-first as the API returns them.
    ordered = sorted(
        releases, key=lambda r: r.get("tag_name") != target_tag
    )
    manifest = None
    for rel in ordered:
        if rel.get("tag_name") == target_tag:
            for a in rel.get("assets", []):
                if a["name"] == "delta-manifest.json":
                    subprocess.run(
                        ["gh", "release", "download", target_tag,
                         "-R", repo, "--pattern",
                         "delta-manifest.json", "--dir", tmp,
                         "--clobber"],
                        capture_output=True, text=True,
                    )
                    mpath = os.path.join(tmp, "delta-manifest.json")
                    if os.path.exists(mpath):
                        with open(mpath) as f:
                            manifest = json.load(f)
    for rel in ordered:
        for a in rel.get("assets", []):
            if not fnmatch.fnmatch(a["name"], pattern):
                continue
            digest = (a.get("digest") or "").removeprefix("sha256:")
            if digest and digest == new_sha:
                continue  # already this exact build
            tag = rel["tag_name"]
            r = subprocess.run(
                ["gh", "release", "download", tag, "-R", repo,
                 "--pattern", a["name"], "--dir", tmp,
                 "--clobber"],
                capture_output=True, text=True,
            )
            path = os.path.join(tmp, a["name"])
            if r.returncode == 0 and os.path.exists(path):
                print(f"delta-producer: previous asset "
                      f"{a['name']} from {tag} "
                      f"({os.path.getsize(path)} bytes)")
                return path, manifest
            print(f"delta-producer: could not download "
                  f"{a['name']} from {tag}: {r.stderr.strip()}")
    return None, manifest


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--app", required=True, help="manifest app slug")
    ap.add_argument("--version", required=True)
    ap.add_argument("--platform", required=True,
                    choices=["windows", "macos"])
    ap.add_argument("--asset", required=True,
                    help="new release asset file")
    ap.add_argument("--out-dir", required=True)
    ap.add_argument("--repo",
                    help="owner/name; fetch previous asset via gh")
    ap.add_argument("--previous-pattern",
                    help="glob for the previous asset name")
    ap.add_argument("--previous",
                    help="previous asset file (skips the gh fetch)")
    ap.add_argument("--manifest-in",
                    help="existing manifest to merge into")
    args = ap.parse_args()

    with open(args.asset, "rb") as f:
        new = f.read()
    asset_name = os.path.basename(args.asset)
    version = args.version.lstrip("v")
    entry = {
        "platform": args.platform,
        "asset_name": asset_name,
        "full_sha256": sha256(new),
        "full_size": len(new),
        "deltas": [],
    }

    manifest = None
    previous = args.previous
    with tempfile.TemporaryDirectory() as tmp:
        if previous is None and args.repo:
            pattern = args.previous_pattern or asset_name
            try:
                previous, manifest = fetch_previous(
                    args.repo, version, pattern,
                    entry["full_sha256"], tmp,
                )
            except Exception as e:
                # A fetch failure must not fail the build or
                # invent a delta: manifest goes out with no
                # deltas and updaters download in full.
                print(f"delta-producer: previous fetch failed: {e}")
                previous, manifest = None, manifest
        if args.manifest_in and os.path.exists(args.manifest_in):
            with open(args.manifest_in) as f:
                manifest = json.load(f)

        reason = None
        if previous is None or not os.path.exists(previous):
            reason = "no previous published asset"
        else:
            with open(previous, "rb") as f:
                old = f.read()
            if sha256(old) == entry["full_sha256"]:
                reason = "previous asset is this exact build"
            else:
                import bsdiff4

                delta = bsdiff4.diff(old, new)
                # Fail closed: only ship a delta that
                # reconstructs the exact new asset.
                if sha256(bsdiff4.patch(old, delta)) != \
                        entry["full_sha256"]:
                    print("delta-producer: ERROR delta does not "
                          "reconstruct the new asset; refusing")
                    return 1
                if len(delta) >= len(new):
                    reason = (f"delta {len(delta)} bytes is not "
                              f"smaller than full {len(new)}")
                else:
                    os.makedirs(args.out_dir, exist_ok=True)
                    delta_name = (
                        f"{asset_name}.from-"
                        f"{sha256(old)[:12]}.delta"
                    )
                    with open(os.path.join(args.out_dir,
                                           delta_name),
                              "wb") as f:
                        f.write(delta)
                    entry["deltas"].append({
                        "from_sha256": sha256(old),
                        "from_size": len(old),
                        "delta_asset": delta_name,
                        "delta_sha256": sha256(delta),
                        "delta_size": len(delta),
                        "algorithm": "bsdiff",
                    })
                    print(f"delta-producer: path=delta "
                          f"asset={asset_name} "
                          f"full_bytes={len(new)} "
                          f"delta_bytes={len(delta)} "
                          f"saved_bytes={len(new) - len(delta)} "
                          f"from_sha256={sha256(old)[:12]}")
        if reason:
            print(f"delta-producer: path=full-only "
                  f"asset={asset_name} reason={reason}")

    # Merge: keep other platforms' entries from a manifest
    # for this same version, replace this platform's.
    assets = []
    if manifest and manifest.get("schema") == 1 and \
            str(manifest.get("version", "")).lstrip("v") == version:
        assets = [
            a for a in manifest.get("assets", [])
            if not (a.get("platform") == args.platform
                    and a.get("asset_name") == asset_name)
        ]
    assets.append(entry)
    out = {
        "schema": 1,
        "app": args.app,
        "version": version,
        "assets": assets,
    }
    os.makedirs(args.out_dir, exist_ok=True)
    mpath = os.path.join(args.out_dir, "delta-manifest.json")
    with open(mpath, "w") as f:
        json.dump(out, f, indent=2)
        f.write("\n")
    print(f"delta-producer: wrote {mpath} "
          f"entries={len(assets)} deltas={len(entry['deltas'])}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
