<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/logo-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/images/logo-light.png">
  <img alt="DiskReview · Обзор диска" src="docs/images/logo-light.png" width="400">
</picture>

<br><br>

[![Скачивания](https://img.shields.io/github/downloads/QIISIT/DiskReview/total?label=downloads&color=2ea043)](https://github.com/QIISIT/DiskReview/releases)
[![Выпуск](https://img.shields.io/github/v/release/QIISIT/DiskReview?label=release&color=e8453c)](https://github.com/QIISIT/DiskReview/releases/latest)
[![Платформы](https://img.shields.io/badge/platform-Windows%20%7C%20Linux-0a7bbb)](#скачать)
[![Лицензия](https://img.shields.io/badge/license-GPL--3.0-8957e5)](LICENSE)
[![Задачи](https://img.shields.io/github/issues/QIISIT/DiskReview?color=d4a72c)](https://github.com/QIISIT/DiskReview/issues)

</div>

## Что такое DiskReview?

**DiskReview** показывает, какие файлы занимают место в проверяемых каталогах Windows и Linux. Можно изучить причины классификации, выбрать нужные пути и сверить полный план перед отправкой в системную корзину.

![Главное окно DiskReview](docs/images/screenshot.png)
<p align="center"><i>Главный экран DiskReview</i></p>

[![Rust](https://img.shields.io/badge/made%20with-Rust-e8453c?style=for-the-badge)](docs/DEVELOPMENT.md)
[![Slint](https://img.shields.io/badge/built%20with-Slint-41cd52?style=for-the-badge)](https://slint.dev/)
[![Скачать](https://img.shields.io/github/v/release/QIISIT/DiskReview?style=for-the-badge&label=download&color=3a7bd5)](https://github.com/QIISIT/DiskReview/releases/latest)

## Что умеет DiskReview

- **Два режима очистки.** Быстрая проверяет основные профили, глубокая добавляет другие браузеры, профили и обзор временных файлов. В обоих режимах после проверки можно изменить выбор и открыть план переноса в корзину. К очистке подходит распознанный кэш, который не использовался минимум 7 дней.
- **Объясняет результат.** Для каждого файла видны источник, размер и причина, по которой он распознан как кэш, защищён или пропущен.
- **Группирует файлы на карте места.** Карта показывает размеры кэша по браузерам и типам, а также объём временных файлов. Из категории можно открыть список с именами и путями.
- **Помогает проверить выбор.** Перед переносом в корзину видны пути и объём по томам. Для файла можно открыть его папку или добавить исключение. Исключения снимаются в настройках или в сведениях о файле. Для отдельных личных файлов предусмотрено предупреждение перед переносом в корзину.
- **Настраивает оформление.** Для акцента и фона можно задать RGB с предпросмотром и выбрать обычный или затемнённый фон.
- **Сохраняет журнал.** В нём остаются результаты операций и записи, которые нужно проверить после прерывания.
- **Показывает приложения и копии.** Доступная история активности отделена от отсутствия данных. Резервные копии можно открыть для просмотра.
- **Показывает службы.** В настройках доступны системные службы Windows и Linux (systemd), их состояние и режим запуска. В Windows можно изменить режим служб «Печать» и «Факс» с сохранением исходного.
- **Даёт доступ к обслуживанию Windows.** Для распознанных MSI и выбранных системных компонентов предусмотрены подтверждение и сообщение с результатом. Для OneDrive и Cortana доступна повторная попытка через PowerShell с запросом прав администратора.

## Скачать

**[Последняя версия DiskReview](https://github.com/QIISIT/DiskReview/releases/latest)**

| Система | Что скачать |
| --- | --- |
| Windows 10/11 x64 | **Setup.exe** устанавливает программу. **Portable ZIP** содержит самостоятельный DiskReview.exe. |
| Linux x64 | **Portable tar.gz** запускается через `start.sh`. Скрипт `install.sh` устанавливает недостающие пакеты и добавляет приложение в меню. [Ubuntu, Debian и Arch](packaging/linux/INSTALL.md) |

Файлы SHA-256 находятся рядом со сборками. Тема, исключения и журнал сохраняются в локальном профиле. При обновлении программа использует прежние настройки.

## Обновление

Запустите новый установщик поверх существующей версии. Настройки и журнал хранятся в профиле пользователя.

В разделе «Настройки → Обновления» можно проверить релизы GitHub без входа в аккаунт и установить новую версию с перезапуском. Если включить «Устанавливать обновления при закрытии», DiskReview скачает и проверит подходящий пакет в фоне и установит его после закрытия приложения.

## Для разработчиков

[Сборка и проверки](docs/DEVELOPMENT.md) · [Архитектура](docs/architecture.md) · [Этапы разработки](docs/roadmap.md)

## Лицензия

DiskReview распространяется по [GNU General Public License 3.0](LICENSE). Пиктограммы Lucide включены с их собственными уведомлениями. [Лицензия Lucide](crates/diskreview-desktop/ui/icons/LICENSE-Lucide.txt)

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/v1.16.1/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev/)

---

**English.** DiskReview reviews files and moves selected, recognised cache entries to the system trash on Windows and Linux. [Download DiskReview](https://github.com/QIISIT/DiskReview/releases/latest) · [GPL 3.0](LICENSE)
