#!/usr/bin/env bash
# Stage the evaluation-only transfer set outside the native fixture registry.
set -euo pipefail
if [[ $# != 1 ]]; then
    echo "usage: $0 NEW_DIRECTORY" >&2
    exit 2
fi
dest=$1
mkdir -- "$dest"
staging=$(mktemp -d "$dest/.staging.XXXXXX")
cleanup() {
    rm -rf -- "$staging"
    rmdir -- "$dest" 2>/dev/null || true
}
trap cleanup EXIT
revision=59c283d557bf0605bb345cef6d5521bc93948484
tasks=(
    cedar_authorization-0062a76719bc2b2148d7
    cedar_authorization-00a804ddf1ad7b45e29f
    openfga-check-01396e8cb9093669f4af
    openfga-check-0149e0c848d4f4891ec2
    openfga-list-objects-01d4f39dd4bdc68e39fc
    openfga-list-objects-040975bd20db496d0ae8
)
source_url="https://huggingface.co/datasets/harness-hub/UltraTerminal/resolve/$revision"
# Keep the upstream Harbor layout, including its separate verifier and oracle.
files=(task.toml instruction.md environment/Dockerfile solution/reference.json
       solution/solve.sh tests/expected.json tests/grading.py tests/test.sh tests/verify.py)
for task in "${tasks[@]}"; do
    task_dir="$staging/tasks/$task"
    mkdir -p "$task_dir"/{environment,solution,tests}
    for file in "${files[@]}"; do
        curl --fail --silent --show-error --location --retry 3 \
            "$source_url/tasks/$task/$file" --output "$task_dir/$file"
        test -s "$task_dir/$file"
    done
    chmod +x "$task_dir/solution/solve.sh" "$task_dir/tests/test.sh"
done
mv -- "$staging/tasks" "$dest/tasks"
