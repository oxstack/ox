#!/bin/sh
# Platform-neutral checks that do not need Swift or Xcode.
set -eu

cd "$(dirname "$0")/.."
python3 -m unittest discover -s tests -p 'test_*.py' -v
