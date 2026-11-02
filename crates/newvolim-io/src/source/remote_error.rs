use std::fmt;
use url::Url;

#[cfg(feature = "source-http")]
#[derive(Debug)]
pub enum RemoteSourcePolicyError {
    InvalidHost(String),
    NotAllowed(Url),
    UnsafeUrl(Url),
    Url(url::ParseError),
}

#[cfg(not(feature = "source-http"))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemoteSourcePolicyError {
    Unavailable(String),
}

impl fmt::Display for RemoteSourcePolicyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[cfg(feature = "source-http")]
        match self {
            Self::InvalidHost(host) => write!(formatter, "invalid allowed remote host {host:?}"),
            Self::NotAllowed(url) => write!(formatter, "remote source is not allow-listed: {url}"),
            Self::UnsafeUrl(url) => {
                write!(
                    formatter,
                    "remote source must be credential-free HTTPS: {url}"
                )
            }
            Self::Url(error) => write!(formatter, "invalid remote source URL: {error}"),
        }
        #[cfg(not(feature = "source-http"))]
        match self {
            Self::Unavailable(value) => write!(
                formatter,
                "HTTPS dataset sources are not compiled in: {value}"
            ),
        }
    }
}

impl std::error::Error for RemoteSourcePolicyError {}

#[cfg(feature = "source-http")]
#[derive(Debug)]
pub enum RemoteFetchError {
    Http(reqwest::Error),
    InvalidByteLimit,
    Read(std::io::Error),
    InvalidRedirectLocation,
    MissingRedirectLocation,
    Policy(RemoteSourcePolicyError),
    NotFound,
    TooLarge,
    TooManyRedirects,
    Url(url::ParseError),
}

#[cfg(not(feature = "source-http"))]
#[derive(Debug)]
pub enum RemoteFetchError {
    Unavailable,
}

impl fmt::Display for RemoteFetchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[cfg(feature = "source-http")]
        match self {
            Self::Http(error) => write!(formatter, "remote asset request failed: {error}"),
            Self::InvalidByteLimit => write!(formatter, "remote asset byte limit must be non-zero"),
            Self::Read(error) => write!(formatter, "remote asset response read failed: {error}"),
            Self::InvalidRedirectLocation => {
                write!(formatter, "remote redirect has a non-UTF-8 location")
            }
            Self::MissingRedirectLocation => write!(formatter, "remote redirect lacks a location"),
            Self::Policy(error) => write!(formatter, "remote redirect/source rejected: {error}"),
            Self::NotFound => write!(formatter, "remote asset was not found"),
            Self::TooLarge => write!(formatter, "remote asset exceeds the configured size limit"),
            Self::TooManyRedirects => write!(formatter, "remote source exceeded redirect limit"),
            Self::Url(error) => write!(formatter, "invalid remote redirect URL: {error}"),
        }
        #[cfg(not(feature = "source-http"))]
        write!(formatter, "HTTPS dataset sources are not compiled in")
    }
}

impl std::error::Error for RemoteFetchError {}

#[derive(Debug)]
pub enum RemoteMetadataError {
    Fetch(RemoteFetchError),
    InvalidRootUrl(Url),
    Json(serde_json::Error),
    Policy(RemoteSourcePolicyError),
    Url(url::ParseError),
}

impl fmt::Display for RemoteMetadataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fetch(error) => write!(f, "remote OME-Zarr metadata fetch failed: {error}"),
            Self::InvalidRootUrl(url) => write!(
                f,
                "remote OME-Zarr root cannot contain a query or fragment: {url}"
            ),
            Self::Json(error) => write!(f, "invalid remote OME-Zarr metadata: {error}"),
            Self::Policy(error) => write!(f, "remote OME-Zarr root rejected: {error}"),
            Self::Url(error) => write!(f, "invalid remote OME-Zarr metadata URL: {error}"),
        }
    }
}

impl std::error::Error for RemoteMetadataError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Fetch(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Policy(error) => Some(error),
            Self::Url(error) => Some(error),
            Self::InvalidRootUrl(_) => None,
        }
    }
}
