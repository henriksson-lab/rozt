use std::{
    fmt,
    path::{Path, PathBuf},
};

/// Local filesystem capability used by desktop and server callers before opening a dataset.
///
/// Paths are canonicalized before comparison, so a symlink under an allowed root cannot escape
/// that root. An empty policy grants no filesystem access; callers must opt in to each root.
#[derive(Clone, Debug, Default)]
pub struct LocalSourcePolicy {
    roots: Vec<PathBuf>,
}

impl LocalSourcePolicy {
    pub fn new(roots: impl IntoIterator<Item = PathBuf>) -> Result<Self, SourcePolicyError> {
        let mut canonical_roots = Vec::new();
        for root in roots {
            let root = root.canonicalize().map_err(SourcePolicyError::Io)?;
            if !root.is_dir() {
                return Err(SourcePolicyError::NotDirectory(root));
            }
            if !canonical_roots.contains(&root) {
                canonical_roots.push(root);
            }
        }
        Ok(Self {
            roots: canonical_roots,
        })
    }

    pub fn authorize(&self, candidate: impl AsRef<Path>) -> Result<PathBuf, SourcePolicyError> {
        let candidate = candidate
            .as_ref()
            .canonicalize()
            .map_err(SourcePolicyError::Io)?;
        if !candidate.is_dir() {
            return Err(SourcePolicyError::NotDirectory(candidate));
        }
        if self.roots.iter().any(|root| candidate.starts_with(root)) {
            Ok(candidate)
        } else {
            Err(SourcePolicyError::NotAllowed(candidate))
        }
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }
}

#[derive(Debug)]
pub enum SourcePolicyError {
    Io(std::io::Error),
    NotAllowed(PathBuf),
    NotDirectory(PathBuf),
}

impl fmt::Display for SourcePolicyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "local source filesystem error: {error}"),
            Self::NotAllowed(path) => write!(
                formatter,
                "local source is outside the configured allow-list: {}",
                path.display()
            ),
            Self::NotDirectory(path) => {
                write!(
                    formatter,
                    "local source is not a directory: {}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for SourcePolicyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::NotAllowed(_) | Self::NotDirectory(_) => None,
        }
    }
}
