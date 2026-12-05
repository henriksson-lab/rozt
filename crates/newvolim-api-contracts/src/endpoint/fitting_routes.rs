// Route contracts of fittings (generic `rozt.fitting/1` documents: members, arrangements and link sets published by
// external producers; arrangements are also saved by users from the Fitting ribbon). Included into `endpoints.rs`,
// whose imports it uses.

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FittingPath {
    pub id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FittingPartPath {
    pub id: String,
    pub part: String,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FittingListQuery {
    /// Only fittings with a member showing this dataset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset: Option<String>,
    /// Only fittings of this search status source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FittingGetQuery {
    /// A retained earlier revision; the newest when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FittingWriteQuery {
    /// Refuse the write (409) unless the fitting is at this revision (0: must not exist yet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArrangementListQuery {
    /// `user` or `producer`; all when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<newvolim_fitting::Author>,
}

declare_route!(
    FITTINGS_LIST,
    FittingsList,
    Get,
    "/v1/fittings",
    path_params = NoParameters,
    query = FittingListQuery,
    body = (),
    response = newvolim_fitting::api::FittingList,
    access = AccessClass::Read
);
declare_route!(
    FITTING_GET,
    FittingGet,
    Get,
    "/v1/fittings/{id}",
    path_params = FittingPath,
    query = FittingGetQuery,
    body = (),
    response = newvolim_fitting::Fitting,
    access = AccessClass::Read
);
declare_route!(
    FITTING_PUT,
    FittingPut,
    Put,
    "/v1/fittings/{id}",
    path_params = FittingPath,
    query = FittingWriteQuery,
    body = newvolim_fitting::Fitting,
    response = newvolim_fitting::api::WriteReceipt,
    access = AccessClass::Write
);
declare_route!(
    FITTING_ARRANGEMENTS,
    FittingArrangements,
    Get,
    "/v1/fittings/{id}/arrangements",
    path_params = FittingPath,
    query = ArrangementListQuery,
    body = (),
    response = newvolim_fitting::api::ArrangementList,
    access = AccessClass::Read
);
declare_route!(
    FITTING_ARRANGEMENT_PUT,
    FittingArrangementPut,
    Put,
    "/v1/fittings/{id}/arrangements/{part}",
    path_params = FittingPartPath,
    query = FittingWriteQuery,
    body = newvolim_fitting::Arrangement,
    response = newvolim_fitting::api::WriteReceipt,
    access = AccessClass::Write
);
declare_route!(
    FITTING_ARRANGEMENT_DELETE,
    FittingArrangementDelete,
    Delete,
    "/v1/fittings/{id}/arrangements/{part}",
    path_params = FittingPartPath,
    query = FittingWriteQuery,
    body = (),
    response = newvolim_fitting::api::WriteReceipt,
    access = AccessClass::Write
);
declare_route!(
    FITTING_LINK_SET_PUT,
    FittingLinkSetPut,
    Put,
    "/v1/fittings/{id}/link-sets/{part}",
    path_params = FittingPartPath,
    query = FittingWriteQuery,
    body = newvolim_fitting::LinkSet,
    response = newvolim_fitting::api::WriteReceipt,
    access = AccessClass::Write
);
declare_route!(
    FITTING_LINK_SET_DELETE,
    FittingLinkSetDelete,
    Delete,
    "/v1/fittings/{id}/link-sets/{part}",
    path_params = FittingPartPath,
    query = FittingWriteQuery,
    body = (),
    response = newvolim_fitting::api::WriteReceipt,
    access = AccessClass::Write
);
