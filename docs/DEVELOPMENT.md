# Разработка DiskReview

Нужен Rust 1.88 или новее. На Linux также нужны компилятор C, pkg-config, Fontconfig и GIO. На Windows используйте Rust с Visual C++ Build Tools и Windows SDK. Для создания установщика Windows нужен NSIS.

На Ubuntu и Debian установите зависимости сборки:

~~~sh
sudo apt-get update
sudo apt-get install build-essential pkg-config libfontconfig1-dev libglib2.0-bin
~~~

На Arch установите зависимости сборки:

~~~sh
sudo pacman -S --needed base-devel pkgconf fontconfig glib2
~~~

## Сборка и проверка

Команды выполняются из корня репозитория.

~~~sh
cargo run --locked
cargo test --locked --workspace
cargo build --locked
python3 tests/review.py target/debug/diskreview
~~~

На Windows используйте `py -3 tests/review.py target/debug/diskreview.exe`. Команда `diskreview --scan-json` печатает результаты проверки. Для просмотра отдельной папки добавьте `--folder ПУТЬ`.

## Упаковка

~~~sh
python3 scripts/package.py
~~~

На Windows используйте `py -3 scripts/package.py --target x86_64-pc-windows-msvc`. Упаковщик ищет `makensis` в PATH или стандартном каталоге NSIS. Его можно указать параметром `--makensis`. Пакеты и файлы SHA-256 появятся в папке `dist`.

Каталог исходников выпуска состоит из файлов Git-тега, включая Cargo.lock, правила TOML, интерфейс Slint, тесты и скрипты упаковки. Cargo загружает зафиксированные версии зависимостей. Текст GPL 3.0 включён в каждый пакет.

Исполняемое приложение находится в `crates/diskreview-desktop`. Библиотека `crates/diskreview-core` отвечает за правила, платформенные адаптеры и SQLite. [Архитектура](architecture.md)
