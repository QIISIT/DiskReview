# Установка DiskReview на Linux x86_64

Готовая сборка рассчитана на графический сеанс с X11 или Wayland. Установщик добавляет программу в меню текущего пользователя. Он запрашивает sudo только для установки отсутствующих системных пакетов.

## Ubuntu, Debian и Arch

Автоматическая установка одинакова для всех трёх систем. В папке со скачанным архивом выполните:

~~~sh
tar -xzf DiskReview-0.2.0-Linux-x64-portable.tar.gz
cd DiskReview
./install.sh
~~~

После установки откройте «Обзор диска» из меню приложений. Для запуска из распакованной папки используйте `./start.sh`.

## Ubuntu

Ручная установка системных пакетов и программы:

~~~sh
sudo apt-get update
sudo apt-get install --no-install-recommends libfontconfig1 libx11-6 libxcb1 libxkbcommon0 libxkbcommon-x11-0 libxcursor1 libxi6 libxrandr2 libwayland-client0 libwayland-cursor0 curl libglib2.0-bin gvfs xdg-utils
tar -xzf DiskReview-0.2.0-Linux-x64-portable.tar.gz
cd DiskReview
./install.sh --no-deps
~~~

## Debian

Ручная установка системных пакетов и программы:

~~~sh
sudo apt-get update
sudo apt-get install --no-install-recommends libfontconfig1 libx11-6 libxcb1 libxkbcommon0 libxkbcommon-x11-0 libxcursor1 libxi6 libxrandr2 libwayland-client0 libwayland-cursor0 curl libglib2.0-bin gvfs xdg-utils
tar -xzf DiskReview-0.2.0-Linux-x64-portable.tar.gz
cd DiskReview
./install.sh --no-deps
~~~

## Arch Linux

Ручная установка системных пакетов и программы на актуальной системе:

~~~sh
sudo pacman -S --needed fontconfig libx11 libxcb libxkbcommon libxkbcommon-x11 libxcursor libxi libxrandr wayland curl glib2 gvfs xdg-utils
tar -xzf DiskReview-0.2.0-Linux-x64-portable.tar.gz
cd DiskReview
./install.sh --no-deps
~~~

## Проверка, обновление и удаление

Файл контрольной суммы скачивается вместе с архивом. Выполните проверку из той же папки:

~~~sh
sha256sum -c DiskReview-0.2.0-Linux-x64-portable.tar.gz.sha256
~~~

Для обновления распакуйте новый архив и запустите его установщик поверх текущей версии. В DiskReview также доступен раздел «Настройки → Обновления» с проверкой GitHub Releases. Для удаления программы используйте команду:

~~~sh
"${XDG_DATA_HOME:-$HOME/.local/share}/DiskReview/uninstall.sh"
~~~

Настройки и журнал находятся в отдельном каталоге состояния. Они сохраняются при обновлении и удалении программы.
