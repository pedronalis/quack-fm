//! The confined process that opens one file for a preview: what each job in
//! [`qk_media::sandbox::run`] answers.

use std::ffi::OsString;
use std::path::PathBuf;

use qk_media::{listing_facts, sandbox, thumb};

use crate::preview_details as details;
use crate::preview_load::apart;

/// `quack --preview-worker <job> [options…] -- <files…>`
pub fn main() -> ! {
    let mut args = std::env::args_os().skip(2);
    let job: Vec<OsString> = args.by_ref().take_while(|arg| arg != "--").collect();
    let files: Vec<PathBuf> = args.map(PathBuf::from).collect();
    if job.first().is_some_and(|job| job == sandbox::PLUGINS_JOB) {
        std::process::exit(if qk_media::warm_up() { 0 } else { 1 });
    }
    // Nothing above opens a file, and nothing below can open another one.
    let answer = sandbox::enter(&files);
    let option = |n: usize| job.get(n).and_then(|option| option.to_str()).unwrap_or_default();
    match (option(0), files.first()) {
        (thumb::WORKER_JOB, Some(file)) => {
            let (header, pixels) = thumb::worker_answer(file, option(1).parse().unwrap_or(256));
            answer.send(&[&header, &pixels])
        }
        (apart::WORKER_JOB, Some(file)) => apart::answer(answer, file, option(1)),
        (apart::PDF_TEXT_JOB, Some(file)) => apart::answer_pdf_text(answer, file, option(1) == "pt"),
        (details::CLIPS_JOB, _) => answer.send(&[&serde_json::to_vec(&details::clips_time(&files)).unwrap_or_default()]),
        (listing_facts::WORKER_JOB, _) => listing_facts::answer(answer, &files),
        _ => answer.send(&[]),
    }
}
