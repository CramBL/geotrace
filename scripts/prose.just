set working-directory := ".."

qa := "uv run --project scripts/qa"

# The gate CI runs, over the lines and the commits since origin/trunk.
default: added

# Download the style packages .vale.ini pins into .vale/styles/.
sync:
    {{ qa }} lint-prose sync

# The tracked Markdown files, the whole backlog.
docs:
    {{ qa }} lint-prose docs

# The comments of the Rust, Python, C and C++ sources, the whole backlog.
source:
    {{ qa }} lint-prose source

# The comments of the justfiles, CMake files, TOML files and workflows, the whole backlog.
scripts:
    {{ qa }} lint-prose scripts

# Every commit message in RANGE, failing on a body over the length ceiling.
commits RANGE="origin/trunk..HEAD":
    {{ qa }} lint-prose commits {{ RANGE }}
    {{ qa }} check-commit-length {{ RANGE }}

# Alerts on lines added since BASE, as GitHub annotations, failing on an error or a commit body over the length ceiling.
added BASE="origin/trunk":
    {{ qa }} lint-prose added {{ BASE }}
    {{ qa }} check-commit-length {{ BASE }}..HEAD

# Every surface, the whole backlog.
all: docs source scripts commits
