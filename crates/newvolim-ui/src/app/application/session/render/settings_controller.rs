use super::super::{
    requests::WorkspaceRequestController,
    resources::{RenderContext, RenderContextAuthority},
    shell_controller::SessionShellController,
};
use crate::app::services::http_client::{get_route, post_route};
use crate::dataset_workspace::DatasetCommand;
use leptos::prelude::*;
use leptos::task::spawn_local;
use newvolim_protocol::SceneSettings;
use std::rc::Rc;

#[derive(Clone)]
pub(super) struct SceneSettingsPresentationPort {
    busy_changed: Rc<dyn Fn()>,
    synchronized: Rc<dyn Fn()>,
}

impl SceneSettingsPresentationPort {
    pub(super) fn new(
        busy_changed: impl Fn() + 'static,
        synchronized: impl Fn() + 'static,
    ) -> Self {
        Self {
            busy_changed: Rc::new(busy_changed),
            synchronized: Rc::new(synchronized),
        }
    }
}

/// Owns settings projection and the latest-only settings persistence state machine.
pub(super) struct SceneSettingsController;

impl SceneSettingsController {
    pub(super) fn refresh(
        requests: WorkspaceRequestController,
        contexts: RenderContextAuthority,
        shell: SessionShellController,
    ) {
        let Some(identity) = requests.identity() else {
            return;
        };
        let context = contexts.capture();
        let commands = context.workspace().commands();
        let runtime = context.runtime();
        spawn_local(async move {
            let result = async {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::GetSceneSettings,
                >(
                    &identity.origin,
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: identity.route_name.clone(),
                    },
                    &newvolim_protocol::NoParameters {},
                )?;
                get_route(&target).await
            }
            .await;
            match result {
                Ok(settings) if requests.accepts(&identity) => {
                    runtime.apply(crate::app::services::dataset_tab_session::DatasetRuntimeCommand::DepthScaleChanged(settings.depth_scale));
                    commands
                        .clone()
                        .dispatch(DatasetCommand::TimepointSelected(settings.timepoint));
                    commands.dispatch(DatasetCommand::TimeAxisLoaded(settings.timepoint_count));
                    runtime.apply(crate::app::services::dataset_tab_session::DatasetRuntimeCommand::TimeSelectionPolicyChanged(settings.time_selection_policy));
                }
                Ok(_) => {}
                Err(message) if requests.accepts(&identity) => shell.fail(message.to_string()),
                Err(_) => {}
            }
        });
    }

    pub(super) fn current(context: &RenderContext) -> SceneSettings {
        SceneSettings {
            depth_scale: context.runtime().depth_scale().get_untracked(),
            timepoint: context.workspace().timepoint.get_untracked(),
            timepoint_count: context.workspace().timepoint_count.get_untracked(),
            time_selection_policy: context.runtime().time_selection_policy().get_untracked(),
        }
    }

    pub(super) fn queue(
        requests: WorkspaceRequestController,
        contexts: RenderContextAuthority,
        shell: SessionShellController,
        presentation: SceneSettingsPresentationPort,
    ) {
        let context = contexts.capture();
        let wanted = Self::current(&context);
        let render = context.render();
        if render.invalidation().settings_inflight() {
            render.apply(crate::app::services::render_store::RenderCommand::SettingsQueued(wanted));
            return;
        }
        let Some(identity) = requests.identity() else {
            return;
        };
        Self::post(
            requests,
            shell,
            presentation,
            identity,
            context.workspace(),
            context.runtime(),
            render,
            wanted,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn post(
        requests: WorkspaceRequestController,
        shell: SessionShellController,
        presentation: SceneSettingsPresentationPort,
        identity: crate::app::core::workspace_request::WorkspaceRequestIdentity,
        workspace: crate::app::services::dataset_workspace::DatasetWorkspace,
        runtime: crate::app::services::dataset_tab_session::DatasetRuntimeStore,
        render: crate::app::services::render_store::RenderStore,
        wanted: SceneSettings,
    ) {
        render.apply(crate::app::services::render_store::RenderCommand::SettingsWriteStarted);
        (presentation.busy_changed)();
        spawn_local(async move {
            let result = async {
                let target = crate::transport::core::route_target::<
                    newvolim_api_contracts::endpoints::SetSceneSettings,
                >(
                    &identity.origin,
                    &newvolim_api_contracts::endpoints::DatasetPath {
                        dataset: identity.route_name.clone(),
                    },
                    &newvolim_protocol::NoParameters {},
                )?;
                post_route(&target, &wanted).await
            }
            .await;
            let active = requests.accepts(&identity);
            match result {
                Ok(settings) => {
                    if render.invalidation().settings_dirty().is_none() {
                        runtime.apply(crate::app::services::dataset_tab_session::DatasetRuntimeCommand::DepthScaleChanged(settings.depth_scale));
                        workspace
                            .commands()
                            .clone()
                            .dispatch(DatasetCommand::TimepointSelected(settings.timepoint));
                        workspace
                            .commands()
                            .dispatch(DatasetCommand::TimeAxisLoaded(settings.timepoint_count));
                        runtime.apply(crate::app::services::dataset_tab_session::DatasetRuntimeCommand::TimeSelectionPolicyChanged(settings.time_selection_policy));
                    }
                    if active {
                        shell.clear_error();
                    }
                }
                Err(message) if active => shell.fail(message.to_string()),
                Err(_) => {}
            }
            render.apply(crate::app::services::render_store::RenderCommand::SettingsWriteFinished);
            (presentation.busy_changed)();
            if let Some(next) = render.invalidation().settings_dirty() {
                render
                    .apply(crate::app::services::render_store::RenderCommand::SettingsQueueDrained);
                Self::post(
                    requests,
                    shell,
                    presentation,
                    identity,
                    workspace,
                    runtime,
                    render,
                    next,
                );
            } else if active {
                render.apply(crate::app::services::render_store::RenderCommand::OrthoSynchronized);
                (presentation.synchronized)();
            }
        });
    }
}
