//! Transport-neutral failures produced while resolving or admitting a job.

#[derive(Clone, Copy, Debug)]
pub(crate) enum JobAdmissionErrorKind {
    Invalid,
    Conflict,
    Unavailable,
    Internal,
}

#[derive(Debug)]
pub(crate) struct JobAdmissionError {
    pub(crate) kind: JobAdmissionErrorKind,
    pub(crate) message: String,
}

impl JobAdmissionError {
    pub(crate) fn new(kind: JobAdmissionErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub(crate) fn into_parts(self) -> (JobAdmissionErrorKind, String) {
        (self.kind, self.message)
    }

    pub(crate) fn into_message(self) -> String {
        self.message
    }
}

impl From<(JobAdmissionErrorKind, String)> for JobAdmissionError {
    fn from((kind, message): (JobAdmissionErrorKind, String)) -> Self {
        Self { kind, message }
    }
}
