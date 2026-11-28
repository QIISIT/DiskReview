#!/bin/sh
set -eu

src=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
case "${1:-}" in
    '') install_deps=1 ;;
    --no-deps) install_deps=0 ;;
    --help)
        printf '%s\n' 'Установка для текущего пользователя: ./install.sh [--no-deps]'
        exit 0 ;;
    *)
        printf '%s\n' 'Допустимый параметр: --no-deps.' >&2
        exit 2 ;;
esac

if [ "$(uname -s)" != Linux ] || [ "$(uname -m)" != x86_64 ]; then
    printf '%s\n' 'Требуется Linux x86_64.' >&2
    exit 1
fi
if [ "$(id -u)" -eq 0 ]; then
    printf '%s\n' 'Запустите install.sh из обычной учётной записи. Программа запросит sudo для пакетов.' >&2
    exit 1
fi
if [ ! -f "$src/diskreview" ]; then
    printf '%s\n' 'Распакуйте весь архив DiskReview перед установкой.' >&2
    exit 1
fi

install_dependencies() {
    . /etc/os-release
    case "${ID:-}" in
        ubuntu|debian)
            set -- libfontconfig1 libx11-6 libxcb1 libxkbcommon0 libxkbcommon-x11-0 libxcursor1 libxi6 libxrandr2 libwayland-client0 libwayland-cursor0 libglib2.0-bin gvfs xdg-utils
            missing=
            for package do
                if [ "$(dpkg-query -W -f='${Status}' "$package" 2>/dev/null || true)" != 'install ok installed' ]; then
                    missing="$missing $package"
                fi
            done
            if [ -n "$missing" ]; then
                sudo apt-get update
                # Package names come from the fixed list above.
                # shellcheck disable=SC2086
                sudo apt-get install --no-install-recommends $missing
            fi ;;
        arch)
            set -- fontconfig libx11 libxcb libxkbcommon libxkbcommon-x11 libxcursor libxi libxrandr wayland glib2 gvfs xdg-utils
            missing=
            for package do
                if ! pacman -Q "$package" >/dev/null 2>&1; then
                    missing="$missing $package"
                fi
            done
            if [ -n "$missing" ]; then
                # Package names come from the fixed list above.
                # shellcheck disable=SC2086
                sudo pacman -S --needed $missing
            fi ;;
        *)
            printf '%s\n' 'Для этого дистрибутива установите зависимости вручную и выполните ./install.sh --no-deps.' >&2
            exit 1 ;;
    esac
}

if [ "$install_deps" -eq 1 ]; then
    install_dependencies
fi

data_dir=${XDG_DATA_HOME:-"$HOME/.local/share"}
case "$data_dir" in
    /*) ;;
    *) printf '%s\n' 'XDG_DATA_HOME должен быть абсолютным путём.' >&2; exit 1 ;;
esac
if [ "$(printf '%s' "$data_dir" | tr -d '\n\r\t')" != "$data_dir" ]; then
    printf '%s\n' 'Путь установки содержит управляющие символы.' >&2
    exit 1
fi
app_dir="$data_dir/DiskReview"
menu_dir="$data_dir/applications"
if [ -L "$app_dir" ] || { [ -e "$app_dir" ] && [ ! -f "$app_dir/.diskreview-install" ]; }; then
    printf '%s\n' "Каталог $app_dir уже занят. Выберите другой XDG_DATA_HOME." >&2
    exit 1
fi
mkdir -p -- "$data_dir" "$menu_dir"
stage=$(mktemp -d "$data_dir/.diskreview-install.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT
trap 'exit 1' HUP INT TERM
mkdir -- "$stage/app"
install -m 755 -- "$src/diskreview" "$src/start.sh" "$src/uninstall.sh" "$stage/app/"
install -m 644 -- "$src/README.txt" "$src/INSTALL.md" "$src/LICENSE.txt" "$src/LICENSE-Lucide.txt" "$src/DiskReview.svg" "$stage/app/"
: > "$stage/app/.diskreview-install"

launcher=$(printf '%s' "$app_dir/start.sh" | sed -e 's/\\/\\\\\\\\/g' -e 's/["$\x60]/\\\\&/g' -e 's/%/%%/g')
icon=$(printf '%s' "$app_dir/DiskReview.svg" | sed -e 's/\\/\\\\/g')
cat > "$stage/io.github.qiisit.DiskReview.desktop" <<DESKTOP
[Desktop Entry]
Version=1.0
Type=Application
Name=DiskReview
Name[ru]=Обзор диска
Comment[ru]=Проверка файлов и перенос выбранного кэша в корзину
Exec="$launcher"
Icon=$icon
Terminal=false
Categories=System;Utility;
DESKTOP
if [ -d "$app_dir" ]; then
    for file in diskreview start.sh uninstall.sh README.txt INSTALL.md LICENSE.txt LICENSE-Lucide.txt DiskReview.svg; do
        mv -fT -- "$stage/app/$file" "$app_dir/$file"
    done
else
    mv -T -- "$stage/app" "$app_dir"
fi
mv -fT -- "$stage/io.github.qiisit.DiskReview.desktop" "$menu_dir/io.github.qiisit.DiskReview.desktop"
printf '%s\n' "DiskReview установлен в $app_dir. Запускайте его из меню приложений или через $app_dir/start.sh."
