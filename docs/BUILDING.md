# Сборка из исходников и проверки

Техническая справка для локальной сборки Подтекста. Карта проекта для разработчиков и агентов лежит в [AGENTS.md](../AGENTS.md). Архитектуру смотрите в [docs/architecture.md](architecture.md), а правила кода (P1-P12) - в [docs/ai/code-style.md](ai/code-style.md).

## Стек

- Ядро: Rust (минимальная поддерживаемая версия 1.92), Tokio, Symphonia, `ort`, `llama.cpp`.
- Окно и интерфейс: Tauri v2, Svelte 5, Vite, TypeScript, Biome.

## Требования и подготовка окружения

1. Установите инструментарий Rust из файла [rust-toolchain.toml](../rust-toolchain.toml).
2. На Linux (Ubuntu 22.04+ или `glibc` 2.35+) для сборки графического окна установите системные пакеты:

```bash
sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev libssl-dev libxdo-dev
```

3. Если вы меняете интерфейс в `ui/web/frontend`, один раз установите зависимости Node.js:

```bash
cd ui/web/frontend && corepack enable && yarn install --immutable
```

## Запуск из исходников

```bash
git clone https://github.com/guest363/Podtekst.git
cd Podtekst
./run.sh          # Нативное окно приложения и локальный API 127.0.0.1:8765
./run.sh --web    # Только веб-интерфейс в браузере без WebKit и GTK
```

## Проверки перед отправкой изменений

Все проверки собраны в скрипте `scripts/verify.sh`. Те же режимы запускает серверная проверка (CI):

```bash
./scripts/verify.sh --fast   # Правила комментариев (P11) и ссылки в документации
./scripts/verify.sh --rust   # Форматирование, clippy и тесты Rust
./scripts/verify.sh --ui     # Линтер, проверка типов, сборка фронта и штамп статики
./scripts/verify.sh --tauri  # Проверка clippy с графической оболочкой Tauri
./scripts/verify.sh --all    # Полный набор проверок
```

После правок во фронтенде команда `--ui` пересобирает статику и обновляет `ui/web/static/.mr-stamp`. Коммитьте их вместе с исходниками: так чистый клон запускается без установленного Node.js.

Если устанавливаете локальные хуки Git (`lefthook install` по конфигурации `lefthook.yml`), они запускают те же режимы `verify.sh` перед отправкой коммитов.

## Правила для патчей

- **Без личных данных (P12).** Не добавляйте в коммиты и тесты `people.json`, `voiceprints.json`, `config.json`, аудиозаписи, журналы работы и скачанные модели. В описаниях изменений указывайте только обезличенные параметры (число каналов, длительность, число спикеров).
- **Чистая сборка.** Предупреждения `cargo clippy -D warnings`, ошибки форматирования и ошибки `yarn lint` / `yarn check` блокируют приёмку.
- **Лицензия.** Изменения принимаются на условиях лицензии [MIT](../LICENSE); отдельное соглашение о передаче прав (CLA) не требуется.
