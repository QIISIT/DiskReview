#!/bin/sh
set -eu

src=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
install_deps=1
portable_dir=
expected=
while [ "$#" -gt 0 ]; do
    case "$1" in
        --no-deps) install_deps=0 ;;
        --portable-update) portable_dir="${2:?Укажите папку программы.}"; shift ;;
        --expect-sha256) expected="${2:?Укажите SHA-256.}"; shift ;;
        --help)
            printf '%s\n' 'Установка для текущего пользователя: ./install.sh [--no-deps]'
            exit 0 ;;
        *)
            printf '%s\n' 'Допустимый параметр: --no-deps.' >&2
            exit 2 ;;
    esac
    shift
done
if [ -n "$portable_dir$expected" ] && [ "$install_deps" -ne 0 ]; then
    exit 2
fi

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
            set -- libfontconfig1 libx11-6 libxcb1 libxkbcommon0 libxkbcommon-x11-0 libxcursor1 libxi6 libxrandr2 libwayland-client0 libwayland-cursor0 curl libglib2.0-bin gvfs xdg-utils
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
            set -- fontconfig libx11 libxcb libxkbcommon libxkbcommon-x11 libxcursor libxi libxrandr wayland curl glib2 gvfs xdg-utils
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

data_dir=${XDG_DATA_HOME:-"$HOME/.local/share"}
app_dir="$data_dir/DiskReview"
if [ -n "$portable_dir" ]; then
    app_dir=$portable_dir
    data_dir=$(dirname -- "$app_dir")
fi
case "$app_dir" in
    /*) ;;
    *) printf '%s\n' 'Путь установки должен быть абсолютным.' >&2; exit 1 ;;
esac
if [ "$(printf '%s' "$app_dir" | tr -d '\n\r\t')" != "$app_dir" ]; then
    printf '%s\n' 'Путь установки содержит управляющие символы.' >&2
    exit 1
fi
menu_dir="$data_dir/applications"
launcher_file=io.github.qiisit.DiskReview.desktop
mkdir -p -- "$data_dir"
exec 9>"$data_dir/.diskreview-install.lock"
if ! flock -n 9; then
    printf '%s\n' 'Другая установка DiskReview уже выполняется.' >&2
    exit 1
fi
if [ -L "$app_dir" ]; then
    printf '%s\n' "Путь $app_dir является ссылкой." >&2
    exit 1
fi
if [ -n "$portable_dir" ]; then
    if [ ! -f "$app_dir/start.sh" ] || [ ! -f "$app_dir/LICENSE-Lucide.txt" ]; then
        printf '%s\n' 'Папка переносной сборки DiskReview не найдена.' >&2
        exit 1
    fi
elif [ -e "$app_dir" ] && [ ! -f "$app_dir/.diskreview-install" ]; then
    printf '%s\n' "Каталог $app_dir уже занят. Выберите другой XDG_DATA_HOME." >&2
    exit 1
fi
if [ -n "$expected" ]; then
    actual=$(sha256sum <"$app_dir/diskreview")
    if [ "${actual%% *}" != "$expected" ]; then
        printf '%s\n' 'DiskReview уже изменён другой установкой.' >&2
        exit 1
    fi
fi
if [ "$install_deps" -eq 1 ]; then
    install_dependencies
fi

stage=$(mktemp -d "$data_dir/.diskreview-install.XXXXXX")
files="start.sh uninstall.sh README.txt INSTALL.md LICENSE.txt LICENSE-Lucide.txt DiskReview.svg diskreview"
replaced=
new_install=0
menu_changed=0
committed=0
finish() {
    result=$?
    trap - EXIT
    set +e
    rollback_failed=0
    if [ "$committed" -eq 0 ]; then
        if [ "$new_install" -eq 1 ]; then
            for file in $files .diskreview-install; do
                rm -f -- "$app_dir/$file" || rollback_failed=1
            done
            rmdir -- "$app_dir" || rollback_failed=1
        else
            for file in $replaced; do
                if [ -f "$stage/backup/$file" ]; then
                    mv -fT -- "$stage/backup/$file" "$app_dir/$file" || rollback_failed=1
                else
                    rm -f -- "$app_dir/$file" || rollback_failed=1
                fi
            done
        fi
        if [ "$menu_changed" -eq 1 ]; then
            if [ -f "$stage/backup/$launcher_file" ]; then
                mv -fT -- "$stage/backup/$launcher_file" "$menu_dir/$launcher_file" || rollback_failed=1
            else
                rm -f -- "$menu_dir/$launcher_file" || rollback_failed=1
            fi
        fi
    fi
    if [ "$rollback_failed" -eq 0 ]; then
        rm -rf -- "$stage"
    else
        printf '%s\n' "Резервные файлы установки сохранены в $stage." >&2
    fi
    exit "$result"
}
trap finish EXIT
trap 'exit 1' HUP INT TERM
mkdir -- "$stage/backup"
mkdir -- "$stage/app"
install -m 755 -- "$src/diskreview" "$src/start.sh" "$src/uninstall.sh" "$stage/app/"
install -m 644 -- "$src/README.txt" "$src/INSTALL.md" "$src/LICENSE.txt" "$src/LICENSE-Lucide.txt" "$src/DiskReview.svg" "$stage/app/"
: > "$stage/app/.diskreview-install"

if [ -z "$portable_dir" ]; then
    mkdir -p -- "$menu_dir"
    if [ -e "$menu_dir/$launcher_file" ] || [ -L "$menu_dir/$launcher_file" ]; then
        if [ ! -f "$menu_dir/$launcher_file" ] || [ -L "$menu_dir/$launcher_file" ]; then
            printf '%s\n' 'Не удалось подготовить ярлык DiskReview.' >&2
            exit 1
        fi
        cp -p -- "$menu_dir/$launcher_file" "$stage/backup/"
    fi
    launcher=$(printf '%s' "$app_dir/start.sh" | sed -e 's/\\/\\\\\\\\/g' -e 's/["$\x60]/\\\\&/g' -e 's/%/%%/g')
    icon=$(printf '%s' "$app_dir/DiskReview.svg" | sed -e 's/\\/\\\\/g')
    cat > "$stage/$launcher_file" <<DESKTOP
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
fi
if [ -d "$app_dir" ]; then
    for file in $files; do
        if [ -e "$app_dir/$file" ] || [ -L "$app_dir/$file" ]; then
            if [ ! -f "$app_dir/$file" ] || [ -L "$app_dir/$file" ]; then
                printf '%s\n' "Не удалось заменить $app_dir/$file." >&2
                exit 1
            fi
            cp -p -- "$app_dir/$file" "$stage/backup/"
        fi
    done
fi
if [ -z "$portable_dir" ]; then
    menu_changed=1
    mv -fT -- "$stage/$launcher_file" "$menu_dir/$launcher_file"
fi
if [ -d "$app_dir" ]; then
    # The executable switches last, after the rest of the package is in place.
    for file in $files; do
        replaced="$file $replaced"
        mv -fT -- "$stage/app/$file" "$app_dir/$file"
    done
else
    mv -T -- "$stage/app" "$app_dir"
    new_install=1
fi
committed=1
printf '%s\n' "DiskReview установлен в $app_dir. Запускайте через $app_dir/start.sh."
