#!/bin/sh
set -eu
app_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

if [ "$(uname -s)" != Linux ] || [ "$(uname -m)" != x86_64 ]; then
    printf '%s\n' 'Эта сборка DiskReview предназначена для Linux x86_64.' >&2
    exit 1
fi

if [ "$#" -eq 0 ] && [ -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]; then
    printf '%s\n' 'Запустите DiskReview из графического сеанса Linux.' >&2
    exit 1
fi

if [ ! -x "$app_dir/diskreview" ]; then
    printf '%s\n' 'Распакуйте весь архив в папку, разрешающую запуск программ.' >&2
    exit 1
fi

exec "$app_dir/diskreview" "$@"
