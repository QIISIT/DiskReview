#!/bin/sh
set -eu
data_dir=${XDG_DATA_HOME:-"$HOME/.local/share"}
case "$data_dir" in
    /*) ;;
    *) printf '%s\n' 'XDG_DATA_HOME должен быть абсолютным путём.' >&2; exit 1 ;;
esac
app_dir="$data_dir/DiskReview"
if [ -d "$data_dir" ]; then
    exec 9>"$data_dir/.diskreview-install.lock"
    if ! flock -n 9; then
        printf '%s\n' 'Другая установка DiskReview уже выполняется.' >&2
        exit 1
    fi
fi
if [ -L "$app_dir" ] || [ ! -f "$app_dir/.diskreview-install" ]; then
    printf '%s\n' 'Установленный экземпляр DiskReview не найден.'
    exit 0
fi
for file in diskreview start.sh uninstall.sh README.txt INSTALL.md LICENSE.txt LICENSE-Lucide.txt DiskReview.svg .diskreview-install .diskreview-update-result; do
    rm -f -- "$app_dir/$file"
done
rm -f -- "$data_dir/applications/io.github.qiisit.DiskReview.desktop"
rmdir -- "$app_dir" 2>/dev/null || true
printf '%s\n' 'DiskReview удалён. Настройки и журнал сохранены.'
