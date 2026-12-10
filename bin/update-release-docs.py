#!/usr/bin/env python3
"""Render/check public download copy from packaging/published-releases.json."""
import argparse
from pathlib import Path
from release_info import Published
root = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--check', action='store_true')
parser.add_argument('--artifact', type=Path, action='append', default=[],
                    help='a published package to verify; repeat for each architecture')
args = parser.parse_args()
release = Published.load(root)
for artifact in args.artifact:
    release.verify_artifact(artifact)
for name, new in release.rendered_files(root).items():
    path = root / name
    if args.check:
        if path.read_text() != new:
            parser.exit(1, f'{name} release metadata is stale; run bin/update-release-docs.py\n')
    else:
        path.write_text(new)
