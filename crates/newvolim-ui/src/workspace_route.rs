//! Typed browser route for the top-level ROZT workspace.

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WorkspacePage {
    #[default]
    Datasets,
    Plates,
    Analysis,
    Jobs,
    Dataset,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WorkspaceRoute {
    pub page: WorkspacePage,
    pub dataset: Option<String>,
    pub job: Option<String>,
    pub plate: Option<String>,
    pub collection: Option<String>,
    pub shared_view: Option<String>,
    pub launch: Option<String>,
}

impl WorkspaceRoute {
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
        }
    }

    pub fn query(&self) -> String {
        let mut values = Vec::<(&str, &str)>::new();
        match self.page {
            WorkspacePage::Datasets => {}
            WorkspacePage::Plates => values.push(("page", "plates")),
            WorkspacePage::Analysis => values.push(("page", "analysis")),
            WorkspacePage::Jobs => values.push(("page", "jobs")),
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
        serde_urlencoded::to_string(values).unwrap_or_default()
    }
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
    fn page_parameter_owns_the_route_instead_of_unrelated_values() {
        let route = WorkspaceRoute::parse("?page=analysis&collection=c&dataset=stale");
        assert_eq!(route.page, WorkspacePage::Analysis);
        assert_eq!(route.collection.as_deref(), Some("c"));
    }
}
