use super::{
    read_source_array_info, read_source_dataset_metadata, DatasetAssetStat, DatasetReadError,
    RemoteMetadataError, MAX_ROOT_METADATA_BYTES,
};
use crate::{
    array::{is_normal_asset_path, normalize_dataset_metadata, ZarrV3Root},
    ArrayInfo, DatasetMetadata,
};
use std::{fmt, io::Read, time::Duration};
use url::Url;

/// Explicit HTTPS host allow-list for future HTTP/S3-backed Zarr stores. It authorizes an origin,
/// never follows a redirect implicitly; the fetch layer must re-authorize every redirect target.
#[derive(Clone, Debug, Default)]
pub struct RemoteSourcePolicy {
    hosts: Vec<String>,
}

impl RemoteSourcePolicy {
    pub fn new(hosts: impl IntoIterator<Item = String>) -> Result<Self, RemoteSourcePolicyError> {
        let mut allowed = Vec::new();
        for host in hosts {
            let host = host.trim().to_ascii_lowercase();
            if host.is_empty() || host.contains('/') || host.contains(':') {
                return Err(RemoteSourcePolicyError::InvalidHost(host));
            }
            if !allowed.contains(&host) {
                allowed.push(host);
            }
        }
        Ok(Self { hosts: allowed })
    }

    pub fn authorize(&self, candidate: &str) -> Result<Url, RemoteSourcePolicyError> {
        let url = Url::parse(candidate).map_err(RemoteSourcePolicyError::Url)?;
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
            return Err(RemoteSourcePolicyError::UnsafeUrl(url));
        }
        if url.port_or_known_default() != Some(443) {
            return Err(RemoteSourcePolicyError::UnsafeUrl(url));
        }
        let host = url
            .host_str()
            .ok_or_else(|| RemoteSourcePolicyError::UnsafeUrl(url.clone()))?;
        if !self.hosts.iter().any(|allowed| allowed == host) {
            return Err(RemoteSourcePolicyError::NotAllowed(url));
        }
        Ok(url)
    }
}

#[derive(Debug)]
pub enum RemoteSourcePolicyError {
    InvalidHost(String),
    NotAllowed(Url),
    UnsafeUrl(Url),
    Url(url::ParseError),
}

impl fmt::Display for RemoteSourcePolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHost(host) => write!(f, "invalid allowed remote host {host:?}"),
            Self::NotAllowed(url) => write!(f, "remote source is not allow-listed: {url}"),
            Self::UnsafeUrl(url) => {
                write!(f, "remote source must be credential-free HTTPS: {url}")
            }
            Self::Url(error) => write!(f, "invalid remote source URL: {error}"),
        }
    }
}

impl std::error::Error for RemoteSourcePolicyError {}

/// Fetch a small remote metadata document. Redirects are intentionally handled here, rather
/// than by reqwest, so every destination passes through [`RemoteSourcePolicy::authorize`].
pub fn fetch_remote_metadata(
    policy: &RemoteSourcePolicy,
    requested: &str,
) -> Result<Vec<u8>, RemoteFetchError> {
    fetch_remote_bytes(policy, requested, MAX_ROOT_METADATA_BYTES)
}

/// Fetch an authorized remote asset under an explicit byte budget. Redirects are disabled in
/// reqwest and re-authorized one at a time, so a permitted HTTPS origin cannot turn this helper
/// into an SSRF redirector.
pub fn fetch_remote_bytes(
    policy: &RemoteSourcePolicy,
    requested: &str,
    max_bytes: u64,
) -> Result<Vec<u8>, RemoteFetchError> {
    const MAX_REDIRECTS: usize = 3;
    if max_bytes == 0 {
        return Err(RemoteFetchError::InvalidByteLimit);
    }
    let read_limit = max_bytes
        .checked_add(1)
        .ok_or(RemoteFetchError::InvalidByteLimit)?;
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(RemoteFetchError::Http)?;
    let mut url = policy
        .authorize(requested)
        .map_err(RemoteFetchError::Policy)?;
    for _ in 0..=MAX_REDIRECTS {
        let response = client
            .get(url.clone())
            .send()
            .map_err(RemoteFetchError::Http)?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .ok_or(RemoteFetchError::MissingRedirectLocation)?
                .to_str()
                .map_err(|_| RemoteFetchError::InvalidRedirectLocation)?;
            let next = url.join(location).map_err(RemoteFetchError::Url)?;
            url = policy
                .authorize(next.as_str())
                .map_err(RemoteFetchError::Policy)?;
            continue;
        }
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(RemoteFetchError::NotFound);
        }
        let response = response
            .error_for_status()
            .map_err(RemoteFetchError::Http)?;
        if response
            .content_length()
            .is_some_and(|length| length > max_bytes)
        {
            return Err(RemoteFetchError::TooLarge);
        }
        let mut response = response;
        let mut bytes = Vec::new();
        response
            .by_ref()
            .take(read_limit)
            .read_to_end(&mut bytes)
            .map_err(RemoteFetchError::Read)?;
        if bytes.len() as u64 > max_bytes {
            return Err(RemoteFetchError::TooLarge);
        }
        return Ok(bytes);
    }
    Err(RemoteFetchError::TooManyRedirects)
}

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

impl fmt::Display for RemoteFetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(error) => write!(f, "remote asset request failed: {error}"),
            Self::InvalidByteLimit => write!(f, "remote asset byte limit must be non-zero"),
            Self::Read(error) => write!(f, "remote asset response read failed: {error}"),
            Self::InvalidRedirectLocation => {
                write!(f, "remote redirect has a non-UTF-8 location")
            }
            Self::MissingRedirectLocation => write!(f, "remote redirect lacks a location"),
            Self::Policy(error) => write!(f, "remote redirect/source rejected: {error}"),
            Self::NotFound => write!(f, "remote asset was not found"),
            Self::TooLarge => write!(f, "remote asset exceeds the configured size limit"),
            Self::TooManyRedirects => write!(f, "remote source exceeded redirect limit"),
            Self::Url(error) => write!(f, "invalid remote redirect URL: {error}"),
        }
    }
}

impl std::error::Error for RemoteFetchError {}

/// Reads OME-NGFF group attributes from a remote Zarr root. The root URL must already be
/// authorized by `policy`; individual metadata URLs and every redirect are authorized again by
/// [`fetch_remote_metadata`]. A root without a trailing slash is treated as a directory, rather
/// than allowing URL resolution to replace its last path segment.
pub fn read_remote_dataset_metadata(
    policy: &RemoteSourcePolicy,
    root: &str,
) -> Result<DatasetMetadata, RemoteMetadataError> {
    let root = remote_root_url(policy, root)?;
    let v3 = root.join("zarr.json").map_err(RemoteMetadataError::Url)?;
    match fetch_remote_metadata(policy, v3.as_str()) {
        Ok(bytes) => {
            let document: ZarrV3Root =
                serde_json::from_slice(&bytes).map_err(RemoteMetadataError::Json)?;
            Ok(normalize_dataset_metadata(
                document.attributes.into_dataset_metadata(),
            ))
        }
        Err(RemoteFetchError::NotFound) => {
            let v2 = root.join(".zattrs").map_err(RemoteMetadataError::Url)?;
            let bytes =
                fetch_remote_metadata(policy, v2.as_str()).map_err(RemoteMetadataError::Fetch)?;
            serde_json::from_slice(&bytes).map_err(RemoteMetadataError::Json)
        }
        Err(error) => Err(RemoteMetadataError::Fetch(error)),
    }
}

pub(crate) fn remote_root_url(
    policy: &RemoteSourcePolicy,
    root: &str,
) -> Result<Url, RemoteMetadataError> {
    let mut root = policy
        .authorize(root)
        .map_err(RemoteMetadataError::Policy)?;
    if root.query().is_some() || root.fragment().is_some() {
        return Err(RemoteMetadataError::InvalidRootUrl(root));
    }
    if !root.path().ends_with('/') {
        let path = format!("{}/", root.path());
        root.set_path(&path);
    }
    Ok(root)
}

/// A capability-scoped HTTPS OME-Zarr root that can derive and fetch bounded chunk assets.
///
/// It intentionally does not accept credentials, query strings, absolute asset paths, or path
/// traversal. S3 profiles and SSH-agent credentials remain separate source implementations;
/// this is the safe generic HTTPS leg shared by metadata and chunk reads.
#[derive(Clone, Debug)]
pub struct RemoteZarrStore {
    policy: RemoteSourcePolicy,
    root: Url,
    max_asset_bytes: u64,
}

impl RemoteZarrStore {
    pub fn new(
        policy: RemoteSourcePolicy,
        root: &str,
        max_asset_bytes: u64,
    ) -> Result<Self, RemoteStoreError> {
        if max_asset_bytes == 0 {
            return Err(RemoteStoreError::InvalidByteLimit);
        }
        let root = remote_root_url(&policy, root).map_err(RemoteStoreError::Root)?;
        Ok(Self {
            policy,
            root,
            max_asset_bytes,
        })
    }

    pub fn root(&self) -> &Url {
        &self.root
    }

    pub fn authority(&self) -> String {
        self.root.to_string()
    }

    pub fn asset_url(&self, asset: &str) -> Result<Url, RemoteStoreError> {
        if !is_normal_asset_path(asset) {
            return Err(RemoteStoreError::InvalidAssetPath(asset.to_owned()));
        }
        self.root.join(asset).map_err(RemoteStoreError::Url)
    }

    pub fn fetch_asset(&self, asset: &str) -> Result<Vec<u8>, RemoteStoreError> {
        let url = self.asset_url(asset)?;
        fetch_remote_bytes(&self.policy, url.as_str(), self.max_asset_bytes)
            .map_err(RemoteStoreError::Fetch)
    }

    pub fn stat_asset(&self, asset: &str) -> Result<DatasetAssetStat, RemoteStoreError> {
        let url = self.asset_url(asset)?;
        let response = self.request(reqwest::Method::HEAD, url, None)?;
        let byte_len = response
            .content_length()
            .ok_or(RemoteStoreError::MissingContentLength)?;
        if byte_len > self.max_asset_bytes {
            return Err(RemoteStoreError::TooLarge);
        }
        let revision = response
            .headers()
            .get(reqwest::header::ETAG)
            .or_else(|| response.headers().get(reqwest::header::LAST_MODIFIED))
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        Ok(DatasetAssetStat { byte_len, revision })
    }

    pub fn read_asset_range(
        &self,
        asset: &str,
        range: std::ops::Range<u64>,
        max_bytes: u64,
    ) -> Result<Vec<u8>, RemoteStoreError> {
        let len = range
            .end
            .checked_sub(range.start)
            .ok_or(RemoteStoreError::InvalidRange)?;
        if max_bytes == 0 || len > max_bytes || len > self.max_asset_bytes {
            return Err(RemoteStoreError::TooLarge);
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        let url = self.asset_url(asset)?;
        let range_header = format!("bytes={}-{}", range.start, range.end - 1);
        let mut response = self.request(reqwest::Method::GET, url, Some(&range_header))?;
        if response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
            return Err(RemoteStoreError::RangeNotSupported(response.status()));
        }
        if response
            .content_length()
            .is_some_and(|actual| actual != len)
        {
            return Err(RemoteStoreError::InvalidRangeResponse);
        }
        let mut bytes = Vec::new();
        response
            .by_ref()
            .take(len + 1)
            .read_to_end(&mut bytes)
            .map_err(RemoteStoreError::Read)?;
        if bytes.len() as u64 != len {
            return Err(RemoteStoreError::InvalidRangeResponse);
        }
        Ok(bytes)
    }

    fn request(
        &self,
        method: reqwest::Method,
        mut url: Url,
        range: Option<&str>,
    ) -> Result<reqwest::blocking::Response, RemoteStoreError> {
        const MAX_REDIRECTS: usize = 3;
        let client = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(RemoteStoreError::Http)?;
        for _ in 0..=MAX_REDIRECTS {
            let mut request = client.request(method.clone(), url.clone());
            if let Some(range) = range {
                request = request.header(reqwest::header::RANGE, range);
            }
            let response = request.send().map_err(RemoteStoreError::Http)?;
            if response.status().is_redirection() {
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .ok_or(RemoteStoreError::MissingRedirectLocation)?
                    .to_str()
                    .map_err(|_| RemoteStoreError::InvalidRedirectLocation)?;
                let next = url.join(location).map_err(RemoteStoreError::Url)?;
                url = self
                    .policy
                    .authorize(next.as_str())
                    .map_err(RemoteStoreError::Policy)?;
                continue;
            }
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Err(RemoteStoreError::NotFound);
            }
            return response.error_for_status().map_err(RemoteStoreError::Http);
        }
        Err(RemoteStoreError::TooManyRedirects)
    }

    /// Reads root OME-NGFF attributes through this store's bounded, capability-scoped fetch
    /// path. As for local roots, Zarr v3 is preferred and legacy Zarr v2 is a fallback only when
    /// the v3 root document is absent.
    pub fn read_dataset_metadata(&self) -> Result<DatasetMetadata, RemoteStoreError> {
        read_source_dataset_metadata(self).map_err(RemoteStoreError::Plugin)
    }

    /// Reads compact metadata for one normal relative array path. The path is derived through
    /// [`Self::asset_url`], so it cannot escape this store's authorized root.
    pub fn read_array_info(&self, relative_path: &str) -> Result<ArrayInfo, RemoteStoreError> {
        read_source_array_info(self, relative_path).map_err(RemoteStoreError::Plugin)
    }
}

#[derive(Debug)]
pub enum RemoteStoreError {
    Fetch(RemoteFetchError),
    InvalidAssetPath(String),
    InvalidByteLimit,
    InvalidRange,
    InvalidRangeResponse,
    InvalidRedirectLocation,
    Json(serde_json::Error),
    Http(reqwest::Error),
    MissingContentLength,
    MissingRedirectLocation,
    NotFound,
    Policy(RemoteSourcePolicyError),
    Plugin(DatasetReadError),
    RangeNotSupported(reqwest::StatusCode),
    Read(std::io::Error),
    Root(RemoteMetadataError),
    Url(url::ParseError),
    TooLarge,
    TooManyRedirects,
}

impl fmt::Display for RemoteStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fetch(error) => write!(formatter, "remote Zarr asset fetch failed: {error}"),
            Self::InvalidAssetPath(path) => write!(
                formatter,
                "remote Zarr asset path must be a non-empty normal relative path: {path:?}"
            ),
            Self::InvalidByteLimit => {
                write!(formatter, "remote Zarr asset byte limit must be non-zero")
            }
            Self::InvalidRange => write!(formatter, "invalid remote byte range"),
            Self::InvalidRangeResponse => {
                write!(formatter, "remote server returned an invalid byte range")
            }
            Self::InvalidRedirectLocation => {
                write!(formatter, "remote redirect location is invalid")
            }
            Self::Json(error) => write!(formatter, "invalid remote OME-Zarr metadata: {error}"),
            Self::Http(error) => write!(formatter, "remote Zarr request failed: {error}"),
            Self::MissingContentLength => write!(
                formatter,
                "remote asset HEAD response has no content length"
            ),
            Self::MissingRedirectLocation => write!(formatter, "remote redirect lacks a location"),
            Self::NotFound => write!(formatter, "remote Zarr asset was not found"),
            Self::Policy(error) => write!(formatter, "remote redirect rejected: {error}"),
            Self::Plugin(error) => write!(formatter, "remote dataset plugin failed: {error}"),
            Self::RangeNotSupported(status) => write!(
                formatter,
                "remote server did not honor the byte range (status {status})"
            ),
            Self::Read(error) => write!(formatter, "remote range response failed: {error}"),
            Self::Root(error) => write!(formatter, "remote Zarr root rejected: {error}"),
            Self::Url(error) => write!(formatter, "invalid remote Zarr asset URL: {error}"),
            Self::TooLarge => write!(formatter, "remote Zarr operation exceeds its byte limit"),
            Self::TooManyRedirects => write!(formatter, "remote source exceeded redirect limit"),
        }
    }
}

impl std::error::Error for RemoteStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Fetch(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Http(error) => Some(error),
            Self::Policy(error) => Some(error),
            Self::Plugin(error) => Some(error),
            Self::Read(error) => Some(error),
            Self::Root(error) => Some(error),
            Self::Url(error) => Some(error),
            Self::InvalidAssetPath(_)
            | Self::InvalidByteLimit
            | Self::InvalidRange
            | Self::InvalidRangeResponse
            | Self::InvalidRedirectLocation
            | Self::MissingContentLength
            | Self::MissingRedirectLocation
            | Self::NotFound
            | Self::RangeNotSupported(_)
            | Self::TooLarge
            | Self::TooManyRedirects => None,
        }
    }
}

impl RemoteStoreError {
    pub fn is_not_found(&self) -> bool {
        matches!(
            self,
            Self::NotFound | Self::Fetch(RemoteFetchError::NotFound)
        )
    }
}
