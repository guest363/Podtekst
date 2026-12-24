use mr_ml::onnx::ctc::GigaCTC;
use mr_ml::onnx::rnnt::GigaAM;
use mr_ml::onnx::whisper::Whisper;

mod ctc;
mod engines;
mod far_field;
mod finish;
mod run;
mod segment;

pub(super) struct AsrModels<'a> {
    pub(super) gigaam: &'a mut Option<GigaAM>,
    pub(super) ctc: &'a mut Option<GigaCTC>,
    pub(super) whisper: &'a mut Option<Whisper>,
}

pub(super) use run::run;

#[cfg(test)]
#[path = "asr_tests.rs"]
mod tests;
