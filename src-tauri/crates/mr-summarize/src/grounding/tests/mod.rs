use super::*;
use crate::artifact::DeadlineSource;
use crate::parse;
use crate::preset::SectionRole;
use crate::text::Utterance;

fn ground(
    parsed: &ParsedSummary,
    transcript: &Transcript,
    preset: &Preset,
    detail: Detail,
    language: Language,
) -> GroundedSummary {
    let mut scorer = NoReranker;
    super::ground(parsed, transcript, preset, detail, language, &mut scorer)
}

fn u(start: f64, speaker: &str, text: &str) -> Utterance {
    Utterance {
        start,
        end: start + 1.0,
        speaker: speaker.into(),
        text: text.into(),
    }
}

fn run(preset: &str, output: &str, utterances: Vec<Utterance>) -> GroundedSummary {
    let mut scorer = NoReranker;
    run_with_scorer(preset, output, utterances, &mut scorer)
}

fn run_with_scorer(
    preset: &str,
    output: &str,
    utterances: Vec<Utterance>,
    scorer: &mut dyn PairScorer,
) -> GroundedSummary {
    let transcript = Transcript { utterances };
    let preset = crate::preset::get(preset).unwrap();
    let parsed = parse::parse(output, preset).unwrap();
    super::ground(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        scorer,
    )
}

fn run_verified(
    preset: &str,
    output: &str,
    utterances: Vec<Utterance>,
    verifier: &mut dyn ClaimVerifier,
) -> GroundedSummary {
    let mut scorer = NoReranker;
    run_verified_with(preset, output, utterances, &mut scorer, verifier)
}

fn run_verified_with(
    preset: &str,
    output: &str,
    utterances: Vec<Utterance>,
    scorer: &mut dyn PairScorer,
    verifier: &mut dyn ClaimVerifier,
) -> GroundedSummary {
    let transcript = Transcript { utterances };
    let preset = crate::preset::get(preset).unwrap();
    let parsed = parse::parse(output, preset).unwrap();
    ground_with_verifier(
        &parsed,
        &transcript,
        preset,
        Detail::Normal,
        Language::Ru,
        scorer,
        verifier,
    )
}

fn verdict_ok(
    id: usize,
    assignee: Option<&str>,
    deadline: Option<&str>,
    turns: Vec<usize>,
) -> VerifyVerdict {
    VerifyVerdict {
        id,
        quote: None,
        confirmed: true,
        uncertain: false,
        note: None,
        assignee: assignee.map(str::to_owned),
        deadline: deadline.map(str::to_owned),
        turns,
    }
}

fn verdict_rejected(id: usize) -> VerifyVerdict {
    VerifyVerdict {
        id,
        quote: None,
        confirmed: false,
        uncertain: false,
        note: None,
        assignee: None,
        deadline: None,
        turns: Vec::new(),
    }
}

struct FnScorer<F>(F);
impl<F: FnMut(&str, &str) -> f32> PairScorer for FnScorer<F> {
    fn score_pairs(&mut self, pairs: &[(&str, &str)]) -> Result<Vec<f32>, String> {
        Ok(pairs.iter().map(|(q, d)| (self.0)(q, d)).collect())
    }
}

struct FnVerifier<F>(F);
impl<F: FnMut(&[VerifyCandidate]) -> Result<Vec<VerifyVerdict>, String>> ClaimVerifier
    for FnVerifier<F>
{
    fn verify_claims(
        &mut self,
        candidates: &[VerifyCandidate],
        _transcript: &Transcript,
        _preset: &Preset,
        _language: Language,
    ) -> Result<Vec<VerifyVerdict>, String> {
        (self.0)(candidates)
    }
}

fn seq_verifier(verdicts: Vec<VerifyVerdict>) -> impl ClaimVerifier {
    let mut offset = 0usize;
    FnVerifier(move |candidates: &[VerifyCandidate]| {
        let end = offset.saturating_add(candidates.len()).min(verdicts.len());
        let slice = verdicts.get(offset..end).unwrap_or(&[]);
        offset += slice.len();
        Ok(slice
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let mut cloned = v.clone();
                cloned.id = i;
                cloned
            })
            .collect())
    })
}

fn sec_items<'a>(summary: &'a GroundedSummary, id: &str) -> &'a [SummaryItem] {
    summary
        .sections
        .iter()
        .find(|s| s.id == id)
        .map(|s| s.items.as_slice())
        .unwrap_or(&[])
}

fn task_meta(item: &SummaryItem) -> (Option<&str>, Option<&str>) {
    let t = item.task.as_ref().unwrap();
    (t.assignee.as_deref(), t.deadline.as_deref())
}

mod candidates;
mod claims;
mod confirmation;
mod dedupe;
mod selection;
mod tasks;
mod verifier;
mod windows;
