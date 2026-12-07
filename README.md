<div align="center">

<img src="icon.png" alt="Подтекст" width="88" height="88" />

# Подтекст (Podtekst)

**Локальная запись встреч, расшифровка по спикерам и итоги - без облака и подписок.**

[**Сайт проекта и загрузка**](https://guest363.github.io/Podtekst/) · [**Скачать релиз**](https://github.com/guest363/Podtekst/releases) · [Документация](#документация)

[![CI](https://github.com/guest363/Podtekst/actions/workflows/ci.yml/badge.svg)](https://github.com/guest363/Podtekst/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/guest363/Podtekst)](https://github.com/guest363/Podtekst/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Platforms: Linux | macOS | Windows](https://img.shields.io/badge/platform-Linux%20%7C%20macOS%20%7C%20Windows-lightgrey.svg)](#платформы)

<br />

<img src="docs/screenshots/demo-walkthrough.gif" alt="Демонстрация интерфейса Подтекст" width="820" />

</div>

---

Я делал Подтекст для себя, когда рабочих встреч стало слишком много. Не хотелось гонять конфиденциальные звонки в облачные сервисы, упираться в лимиты файлов и каждый раз вручную подписывать спикеров. Инструмент пригодился коллегам, поэтому я выложил его в открытый код - пользуйтесь на здоровье.

## Что умеет

- **Разделяет микрофон и собеседников.** Пишет микрофон и системный звук в разные каналы (PipeWire, PulseAudio, WASAPI, ScreenCaptureKit), сводит цифровые дубли и гасит эхо. При необходимости записывает и экран в MP4 вместе со звуком.
- **Сам начинает запись встречи.** Отслеживает звонки в Zoom, Teams, Telegram, Discord, Slack, Яндекс Телемосте, VK Звонках, Контур Толке и браузерах. Программа может предупреждать уведомлением или начинать запись автоматически.
- **Расшифровывает локально на процессоре.** Русский язык распознаёт GigaAM-v4 (235 МБ), а более 30 других языков - Whisper Turbo. Перетащите готовые файлы в окно, и программа обработает их по очереди.
- **Узнаёт спикеров и понимает термины.** Программа разделяет реплики (PyAnnote 3.0) и сопоставляет голоса с сохранёнными профилями. Личный словарь вмещает до 500 терминов, а готовые наборы для IT, маркетинга и права подключаются в один клик.
- **Собирает итоги и метрики речи.** Модель Qwen3.5-9B (на процессоре или видеокарте) выделяет тезисы, решения и задачи. Реранкер сверяет пункты с текстом, чтобы вы одним кликом перешли к нужной фразе в аудио.
- **Отдаёт готовые файлы для заметок.** Рядом с записью сохраняются `.md`, `.txt` и `.transcript.json`. После генерации итогов появляются `.summary.md` и `.summary.json`.

<details>
<summary><strong>Снимки экрана</strong></summary>

| Расшифровка и итоги | Словарь терминов |
| :---: | :---: |
| <img src="docs/screenshots/transcript-view.png" alt="Расшифровка и итоги" width="420" /> | <img src="docs/screenshots/dictionary-view.png" alt="Словарь терминов" width="420" /> |
| **Очередь расшифровки** | **Модели и компоненты** |
| <img src="docs/screenshots/queue-hub.png" alt="Очередь расшифровки" width="420" /> | <img src="docs/screenshots/settings-models.png" alt="Модели ИИ" width="420" /> |

</details>

---

## Платформы

| Платформа | Звук (микрофон и система) | Автозапись | Запись экрана | Итоги (Qwen) | Пакет в [Releases](https://github.com/guest363/Podtekst/releases) |
| :--- | :---: | :---: | :---: | :---: | :--- |
| **Linux** (PipeWire / PulseAudio) | Да | Да | GNOME / PipeWire | CPU / Vulkan | `.AppImage` |
| **Windows** (10 / 11, x64) | WASAPI | Да | ffmpeg `gdigrab` | CPU / Vulkan | `.exe` (NSIS) |
| **macOS** (Apple Silicon, 13.4+) | CoreAudio + ScreenCaptureKit | Реализовано (не тестировалось) | ffmpeg `avfoundation` | CPU / Metal | `.dmg` / `run.command` |

> Сборки не подписаны платными сертификатами Apple и Microsoft. Как открыть приложение при первом запуске и выдать доступ к записи экрана - в [docs/UNSIGNED-INSTALL.md](docs/UNSIGNED-INSTALL.md).

---

## Быстрый старт

1. Скачайте сборку для своей системы на странице [Releases](https://github.com/guest363/Podtekst/releases) или через [сайт проекта](https://guest363.github.io/Podtekst/).
2. Откройте раздел **«Модели ИИ»** в настройках и загрузите базовый комплект (~530 МБ). Программа проверяет файлы по контрольной сумме SHA-256.
3. Нажмите **`Ctrl+Shift+R`** (`Cmd+Shift+R` на macOS) из любого окна, чтобы начать или остановить запись.

**Требования:**

- **Процессор:** x86_64 или Apple Silicon.
- **Память:** от 1,5 ГБ для GigaAM-v4 и от 4 ГБ для Whisper. Для итогов на Qwen3.5-9B нужно от 16 ГБ общей и 8 ГиБ свободной памяти.
- **Форматы:** MP3, WAV, M4A, OGG, Opus, FLAC и MP4 открываются сразу. Для MKV, WebM, MOV, AVI и записи экрана поставьте ffmpeg кнопкой в настройках.

**Запуск из исходников:**

```bash
git clone https://github.com/guest363/Podtekst.git && cd Podtekst
./run.sh          # окно приложения (или ./run.sh --web для браузера на 127.0.0.1:8765)
```

---

## Приватность

Записи, расшифровки и голосовые профили остаются на вашем компьютере. Телеметрии нет. Программа выходит в сеть только по вашей команде: скачать модели с проверкой SHA-256, поставить ffmpeg или ускорение Vulkan. Отдельно по кнопке проверяется новая версия. Подробнее - в [PRIVACY.md](PRIVACY.md) и [SECURITY.md](SECURITY.md).

---

## Документация

| Раздел | О чём |
| :--- | :--- |
| [docs/MODELS.md](docs/MODELS.md) | Схема конвейера, требования моделей, голосовые пакеты и благодарности |
| [docs/CLI.md](docs/CLI.md) | Горячие клавиши, флаги командной строки, пакетная расшифровка и диагностика |
| [docs/BUILDING.md](docs/BUILDING.md) | Стек, системные пакеты для сборки и проверки `verify.sh` |
| [docs/UNSIGNED-INSTALL.md](docs/UNSIGNED-INSTALL.md) | Запуск неподписанных сборок и настройка звука на macOS |
| [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md) | Решение проблем со звуком, разрешениями и логами |
| [docs/architecture.md](docs/architecture.md) | Внутреннее устройство и форматы файлов (для разработчиков и агентов) |
| [docs/COMPONENTS.md](docs/COMPONENTS.md) | Закреплённые версии моделей/ffmpeg и правила их обновления |
| [ROADMAP.md](ROADMAP.md) · [CHANGELOG.md](CHANGELOG.md) | Планы развития и история версий |

---

## Лицензия и поддержка

Код открыт под лицензией [MIT](LICENSE). Лицензии используемых моделей и библиотек перечислены в [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) и [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).

- Нашли ошибку или есть идея по делу - заведите задачу в [Issues](https://github.com/guest363/Podtekst/issues).
- Если программа экономит вам время - поставьте звезду на GitHub или [поддержите автора чаевыми](https://tips.tips/000490393).
