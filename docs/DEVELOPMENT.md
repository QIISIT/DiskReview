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


## Подпись установщика Windows

В GitHub откройте Settings → Secrets and variables → Actions и добавьте два секрета репозитория:

- `DISKREVIEW_WINDOWS_SIGNING_PFX` — содержимое защищённого паролем файла PFX (PKCS#12) в Base64. Сертификат должен подходить для подписи кода. PFX должен содержать экспортируемый закрытый ключ и цепочку сертификатов.
- `DISKREVIEW_WINDOWS_SIGNING_PASSWORD` — пароль PFX.

Для сохранения PFX в секрет через GitHub CLI на Linux можно передать результат напрямую:

~~~sh
base64 -w0 codesign.pfx | gh secret set DISKREVIEW_WINDOWS_SIGNING_PFX
gh secret set DISKREVIEW_WINDOWS_SIGNING_PASSWORD
~~~

Desktop builds использует SignTool из Windows SDK для `*-Setup.exe` в сборках из `main`. При отсутствии PFX шаг завершается успешно и оставляет установщик без подписи. Ошибка подписи, доверия или отметки времени прерывает сборку. После проверки Authenticode пересчитывается SHA-256. PR-сборки не получают секреты, а переносимый архив собирается как прежде.

Запустите Desktop builds на `main`, скачайте артефакт `DiskReview-windows` и выполните `signtool verify /pa /tw /v ПУТЬ_К_Setup.exe` либо откройте вкладку «Цифровые подписи» в свойствах установщика. Проверьте опубликованный рядом SHA-256. Загрузка артефакта для проверки не публикует выпуск.

[Документация SignTool](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool) · [Секреты GitHub Actions](https://docs.github.com/en/actions/how-tos/write-workflows/choose-what-workflows-do/use-secrets)
