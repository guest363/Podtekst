use super::*;

pub(crate) struct Suite {
    pub(crate) file: &'static str,
    pub(crate) rev: String,
    pub(crate) md_before: String,
    pub(crate) texts: [String; 4],
}

pub(crate) fn fixture(c: &Contract) -> Suite {
    // Синтетический транскрипт: canary нужен только для проверки SSE-утечек.
    let texts = [
        format!("{CANARY} Обсудили срок запуска и договорились проверить отчёт до среды."),
        "Решили подготовить план и отправить его коллегам завтра.".to_string(),
        "Вопрос по бюджету остался открытым.".to_string(),
        "Согласовали дату следующей встречи и ответственного за задачи.".to_string(),
    ];
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    let rev = c.write_transcript("contract-sample", &refs);
    let md_before = "# Синтетическая расшифровка\n\n- реплики\n";
    std::fs::write(c.rec.join("contract-sample.md"), md_before).unwrap();
    let wav = c.base.join("src.wav");
    mr_audio::write_stereo_wav(&wav, &vec![0.1; 1600], &vec![0.1; 1600], 16000).unwrap();
    let (st, _, raw) = http(
        c.port,
        "POST",
        "/api/upload",
        &[("X-Filename", "contract-sample.wav")],
        &std::fs::read(&wav).unwrap(),
    );
    assert_eq!(st, 200, "upload: {raw:?}");
    let file = "contract-sample.wav";
    Suite {
        file,
        rev,
        md_before: md_before.to_string(),
        texts,
    }
}
