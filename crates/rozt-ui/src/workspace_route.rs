//! Typed browser route for the top-level ROZT workspace.

use std::collections::HashMap;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::JsValue;

pub use crate::ui_capabilities::WorkspacePageCapability as WorkspacePage;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WorkspaceRoute {
    pub page: WorkspacePage,
    pub dataset: Option<String>,
    pub job: Option<String>,
    pub plate: Option<String>,
    pub collection: Option<String>,
    pub shared_view: Option<String>,
    pub launch: Option<String>,
    /// Selected search status source on the search page.
    pub search: Option<String>,
    /// Pin the graph and event history to a run of this source.
    pub search_run: Option<String>,
}

impl WorkspaceRoute {
    pub fn search_job(job: &rozt_search_status::api::SearchJobPayload, id: &str) -> Self {
        Self {
            page: WorkspacePage::Search,
            search: Some(job.source.clone()),
            search_run: Some(job.run_id(id)),
            ..Self::default()
        }
    }

    pub fn dataset(dataset: impl Into<String>) -> Self {
        Self {
            page: WorkspacePage::Dataset,
            dataset: Some(dataset.into()),
            ..Self::default()
        }
    }

    pub fn parse(search: &str) -> Self {
        let query = search.strip_prefix('?').unwrap_or(search);
        let values =
            serde_urlencoded::from_str::<HashMap<String, String>>(query).unwrap_or_default();
        let page = match values.get("page").map(String::as_str) {
            Some("plates") => WorkspacePage::Plates,
            Some("analysis") => WorkspacePage::Analysis,
            Some("jobs") => WorkspacePage::Jobs,
            Some("search") => WorkspacePage::Search,
            _ if values.contains_key("dataset") => WorkspacePage::Dataset,
            _ => WorkspacePage::Datasets,
        };
        Self {
            page,
            dataset: values.get("dataset").cloned(),
            job: values.get("job").cloned(),
            plate: values.get("plate").cloned(),
            collection: values.get("collection").cloned(),
            shared_view: values.get("sharedView").cloned(),
            launch: values.get("launch").cloned(),
            search: values.get("search").cloned(),
            search_run: values.get("searchRun").cloned(),
        }
    }

    pub fn query(&self) -> String {
        let mut values = Vec::<(&str, &str)>::new();
        match self.page {
            WorkspacePage::Datasets => {}
            WorkspacePage::Plates => values.push(("page", "plates")),
            WorkspacePage::Analysis => values.push(("page", "analysis")),
            WorkspacePage::Jobs => values.push(("page", "jobs")),
            WorkspacePage::Search => values.push(("page", "search")),
            WorkspacePage::Dataset => {}
        }
        if let Some(value) = self.dataset.as_deref() {
            values.push(("dataset", value));
        }
        if let Some(value) = self.job.as_deref() {
            values.push(("job", value));
        }
        if let Some(value) = self.plate.as_deref() {
            values.push(("plate", value));
        }
        if let Some(value) = self.collection.as_deref() {
            values.push(("collection", value));
        }
        if let Some(value) = self.shared_view.as_deref() {
            values.push(("sharedView", value));
        }
        if let Some(value) = self.launch.as_deref() {
            values.push(("launch", value));
        }
        if let Some(value) = self.search.as_deref() {
            values.push(("search", value));
        }
        if let Some(value) = self.search_run.as_deref() {
            values.push(("searchRun", value));
        }
        serde_urlencoded::to_string(values).unwrap_or_default()
    }
}

/// Push a canonical top-level workspace route without reloading the application.
#[cfg(target_arch = "wasm32")]
pub fn update_workspace_url(page: WorkspacePage, dataset: Option<&str>, job: Option<&str>) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let location = window.location();
    let Ok(pathname) = location.pathname() else {
        return;
    };
    let route = WorkspaceRoute {
        page,
        dataset: (page == WorkspacePage::Dataset)
            .then(|| dataset.map(str::to_owned))
            .flatten(),
        job: job.map(str::to_owned),
        plate: (page == WorkspacePage::Plates)
            .then(|| dataset.map(str::to_owned))
            .flatten(),
        collection: (page == WorkspacePage::Analysis)
            .then(|| dataset.map(str::to_owned))
            .flatten(),
        ..WorkspaceRoute::default()
    };
    let query = route.query();
    let url = if query.is_empty() {
        pathname
    } else {
        format!("{pathname}?{query}")
    };
    let current = format!(
        "{}{}",
        location.pathname().unwrap_or_default(),
        location.search().unwrap_or_default()
    );
    if current != url {
        if let Ok(history) = window.history() {
            let _ = history.push_state_with_url(&JsValue::NULL, "", Some(&url));
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub fn open_jobs_launch_url(launch_id: &str) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let location = window.location();
    let Ok(pathname) = location.pathname() else {
        return;
    };
    let query = WorkspaceRoute {
        page: WorkspacePage::Jobs,
        launch: Some(launch_id.to_owned()),
        ..WorkspaceRoute::default()
    }
    .query();
    if let Ok(history) = window.history() {
        let _ =
            history.push_state_with_url(&JsValue::NULL, "", Some(&format!("{pathname}?{query}")));
    }
}

/// Push the search page route with the selected status source.
#[cfg(target_arch = "wasm32")]
pub fn update_search_url(source: Option<&str>, run: Option<&str>) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let location = window.location();
    let Ok(pathname) = location.pathname() else {
        return;
    };
    let query = WorkspaceRoute {
        page: WorkspacePage::Search,
        search: source.map(str::to_owned),
        search_run: run.map(str::to_owned),
        ..WorkspaceRoute::default()
    }
    .query();
    let url = format!("{pathname}?{query}");
    let current = format!("{pathname}{}", location.search().unwrap_or_default());
    if current != url {
        if let Ok(history) = window.history() {
            let _ = history.push_state_with_url(&JsValue::NULL, "", Some(&url));
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub fn show_share_link(relative: &str) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let origin = window.location().origin().unwrap_or_default();
    let url = format!("{}{}", origin.trim_end_matches('/'), relative);
    let _ = window.prompt_with_message_and_default("Copy this shared view link", &url);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_routes_round_trip_reserved_dataset_and_selected_job() {
        let route = WorkspaceRoute {
            page: WorkspacePage::Jobs,
            job: Some("run/1 + review".into()),
            ..WorkspaceRoute::default()
        };
        assert_eq!(WorkspaceRoute::parse(&format!("?{}", route.query())), route);
        let dataset = WorkspaceRoute::dataset("folder/image ? 1");
        assert_eq!(WorkspaceRoute::parse(&dataset.query()), dataset);
    }

    #[test]
    fn search_page_round_trips_its_source() {
        let route = WorkspaceRoute {
            page: WorkspacePage::Search,
            search: Some("h-1".into()),
            ..WorkspaceRoute::default()
        };
        assert_eq!(route.query(), "page=search&search=h-1");
        assert_eq!(WorkspaceRoute::parse(&format!("?{}", route.query())), route);
    }

    #[test]
    fn job_opens_the_requested_run_or_the_runner_default() {
        let mut job = rozt_search_status::api::SearchJobPayload {
            source: "tissue A & B".into(),
            run: None,
            args: Vec::new(),
        };
        for expected in ["rozt-job1", "second"] {
            let route = WorkspaceRoute::search_job(&job, "job1");
            assert_eq!(route.search_run.as_deref(), Some(expected));
            assert_eq!(WorkspaceRoute::parse(&route.query()), route);
            job.run = Some("second".into());
        }
    }

    #[test]
    fn page_parameter_owns_the_route_instead_of_unrelated_values() {
        let route = WorkspaceRoute::parse("?page=analysis&collection=c&dataset=stale");
        assert_eq!(route.page, WorkspacePage::Analysis);
        assert_eq!(route.collection.as_deref(), Some("c"));
    }
}
