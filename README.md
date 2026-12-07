<div align="center">

<img src="icon.png" alt="Подтекст" width="84" height="84" />

# Подтекст (Podtekst)

**Локальная запись встреч, расшифровка по спикерам и итоги - без облака и подписок.**

[**Сайт проекта и загрузка**](https://guest363.github.io/Podtekst/) · [**Скачать релиз**](https://github.com/guest363/Podtekst/releases) · [Документация](#документация)

[![CI](https://github.com/guest363/Podtekst/actions/workflows/ci.yml/badge.svg)](https://github.com/guest363/Podtekst/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/guest363/Podtekst)](https://github.com/guest363/Podtekst/releases)

</div>

Я делал Подтекст для себя, когда рабочих встреч стало слишком много. Не хотелось отправлять звонки в облачные сервисы, упираться в лимиты файлов и вручную подписывать спикеров. Инструмент пригодился коллегам, поэтому я выложил его в открытый код - пользуйтесь на здоровье.

<div align="center">
<img src="docs/screenshots/demo-walkthrough.gif" alt="Демонстрация интерфейса Подтекст" width="760" />
</div>

---

## Что умеет

- **Работает офлайн на процессоре.** Расшифровывает русскую речь и более 30 других языков без видеокарты. Готовые аудио- и видеофайлы можно перетащить в окно и обработать по очереди.
- **Узнаёт спикеров и термины.** Делит текст по участникам и запоминает знакомые голоса. Личный словарь вмещает до 500 терминов, а готовые наборы для IT, маркетинга и права подключаются в один клик.
- **Готовит итоги с привязкой к аудио.** Выделяет тезисы, решения и задачи по одному из 7 шаблонов и отсекает приветствия. Клик по пункту итога сразу открывает нужную реплику в записи.
- **Сам начинает запись встречи.** Находит активный звонок в Zoom, Teams, Telegram, Discord, Яндекс Телемосте, VK Звонках, Контур Толке или браузере. Стартует по уведомлению или автоматически.
- **Отдаёт файлы и метрики речи.** Показывает доли речи, паузы и перехваты. Сохраняет конспект и субтитры в Markdown, TXT, DOCX, PDF (через печать), SRT, VTT и JSON.
- **Отделяет ваш голос от собеседников.** Пишет микрофон и системный звук в разные каналы и гасит эхо даже без наушников. При необходимости записывает и экран в MP4.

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
| **macOS** (Apple Silicon, 13.4+) | CoreAudio + ScreenCaptureKit | Не проверено в звонках | ffmpeg `avfoundation` | CPU / Metal | `.dmg` / `run.command` |

> Сборки не подписаны платными сертификатами Apple и Microsoft. Как открыть приложение при первом запуске и выдать доступ к записи экрана - в [docs/UNSIGNED-INSTALL.md](docs/UNSIGNED-INSTALL.md).

---

## Быстрый старт

1. Скачайте сборку для своей системы на странице [Releases](https://github.com/guest363/Podtekst/releases) или через [сайт проекта](https://guest363.github.io/Podtekst/).
2. Откройте раздел **«Модели ИИ»** в настройках и загрузите базовый комплект (~530 МБ). Программа проверяет файлы по контрольной сумме SHA-256.
3. Нажмите **`Ctrl+Shift+R`** (`Cmd+Shift+R` на macOS) из любого окна, чтобы начать или остановить запись.

**Требования:**

- **Процессор:** x86_64 или Apple Silicon.
- **Память:** от 1,5 ГБ для русской модели и от 4 ГБ для мультиязычной. Для локальных итогов нужно от 16 ГБ общей и 8 ГБ свободной памяти.
- **Форматы:** MP3, WAV, M4A, OGG, Opus, FLAC и MP4 открываются сразу. Для MKV, WebM, MOV, AVI и записи экрана поставьте ffmpeg кнопкой в настройках.

**Запуск из исходников:**

```bash
git clone https://github.com/guest363/Podtekst.git && cd Podtekst
./run.sh          # окно приложения (или ./run.sh --web для браузера на 127.0.0.1:8765)
```

---

## Приватность

Записи, расшифровки и голосовые профили остаются на вашем компьютере. Телеметрии нет. При запуске приложение проверяет только номер последней версии на GitHub. Модели с проверкой SHA-256, ffmpeg, пакет Vulkan и обновления скачиваются только по вашей команде. Подробнее - в [PRIVACY.md](PRIVACY.md) и [SECURITY.md](SECURITY.md).

---

## Документация

**Для работы:**
- [docs/UNSIGNED-INSTALL.md](docs/UNSIGNED-INSTALL.md) - первый запуск без подписи Apple/Microsoft и настройка звука на macOS.
- [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md) - решение проблем со звуком, разрешениями и логами.
- [docs/CLI.md](docs/CLI.md) - горячие клавиши, флаги командной строки, пакетная расшифровка и диагностика.

**Устройство и сборка:**
- [docs/MODELS.md](docs/MODELS.md) - схема конвейера, требования моделей, голосовые пакеты и благодарности.
- [docs/BUILDING.md](docs/BUILDING.md) - стек, системные пакеты для сборки и проверки `verify.sh`.
- [docs/architecture.md](docs/architecture.md) · [docs/COMPONENTS.md](docs/COMPONENTS.md) - архитектура, форматы файлов и пины компонентов.
- [ROADMAP.md](ROADMAP.md) · [CHANGELOG.md](CHANGELOG.md) - планы развития и история версий.

---

## Лицензия и поддержка

Код открыт под лицензией [MIT](LICENSE). Лицензии сторонних моделей и библиотек перечислены в [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) и [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).

- Нашли ошибку или есть идея по делу - откройте задачу в [Issues](https://github.com/guest363/Podtekst/issues).
- Если инструмент экономит вам время - поставьте звезду на GitHub или [поддержите автора чаевыми](https://tips.tips/000490393).
