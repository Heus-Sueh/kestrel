//! Server-aware local model lifecycle coordination and failed-switch recovery.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};

use thiserror::Error;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

use crate::domain::{LoadOptions, ModelId, ModelLoadPolicy, ProviderId, ProviderStatus};
use crate::error::ProviderError;
use crate::ports::provider::{AiProvider, ModelLifecycle};

/// Outcome returned by [`ModelService::ensure_model_loaded`] and [`ModelService::load_model`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelEnsureOutcome {
    /// Model was already loaded on the server or the provider manages no local lifecycle.
    AlreadyReady,
    /// Model was freshly loaded; `unloaded_models` lists any conflicting models unloaded beforehand.
    Loaded { unloaded_models: Vec<ModelId> },
}

/// Structured error returned when model load/unload coordination fails or conflicts.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ModelSwitchError {
    /// Refused to load/switch because another local stream is actively using a conflicting model.
    #[error(
        "cannot switch to model '{requested}' while active stream(s) are running on {}",
        format_model_list(active_models)
    )]
    ActiveStreamConflict {
        active_models: Vec<ModelId>,
        requested: ModelId,
    },
    /// Refused to unload while an active stream is running on the target model.
    #[error("{}", format_unload_conflict(active_models, model_id.as_ref()))]
    UnloadConflict {
        active_models: Vec<ModelId>,
        model_id: Option<ModelId>,
    },
    /// Implicit load refused under [`ModelLoadPolicy::ManualOnly`].
    #[error(
        "model '{model_id}' is not loaded; load it explicitly in Providers while Manual-Only policy is active"
    )]
    ManualLoadRequired { model_id: ModelId },
    /// Loading `target` failed; captures whether any unloaded `previous_model` was restored.
    #[error("{}", format_load_failed(target, cause, previous_model.as_ref(), *previous_restored))]
    LoadFailed {
        target: ModelId,
        #[source]
        cause: ProviderError,
        previous_model: Option<ModelId>,
        previous_restored: bool,
    },
    /// Unloading a model failed before the target switch could proceed.
    #[error("failed to unload model: {0}")]
    UnloadFailed(#[source] ProviderError),
    /// Provider probe or capability check failed.
    #[error(transparent)]
    Provider(#[from] ProviderError),
}

/// Coordinates local model loads and unloads with per-provider async locking.
#[derive(Clone, Default)]
pub struct ModelService {
    locks: Arc<StdMutex<HashMap<ProviderId, Arc<AsyncMutex<()>>>>>,
}

impl fmt::Debug for ModelService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tracked_providers = self
            .locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        f.debug_struct("ModelService")
            .field("tracked_providers", &tracked_providers)
            .finish()
    }
}

impl ModelService {
    /// Creates a new [`ModelService`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Ensures `model_id` is ready for inference according to `policy` and active streams.
    #[expect(
        clippy::too_many_arguments,
        reason = "Explicit policy, residency, and active-stream conflict parameters preserve a clear flat service contract"
    )]
    pub async fn ensure_model_loaded(
        &self,
        provider: &Arc<dyn AiProvider>,
        model_id: &ModelId,
        options: LoadOptions,
        policy: ModelLoadPolicy,
        auto_unload_on_switch: bool,
        active_other_models: &[ModelId],
        cancel: CancellationToken,
    ) -> Result<ModelEnsureOutcome, ModelSwitchError> {
        self.ensure_model_loaded_with_hook(
            provider,
            model_id,
            options,
            policy,
            auto_unload_on_switch,
            active_other_models,
            cancel,
            || {},
        )
        .await
    }

    /// Ensures `model_id` is ready for inference, invoking `on_load_start` immediately
    /// before an actual runtime load begins (skipped when the model is already loaded).
    #[expect(
        clippy::too_many_arguments,
        reason = "Explicit policy, residency, active-stream conflict, and load-start hook preserve a clear flat service contract"
    )]
    pub async fn ensure_model_loaded_with_hook<F>(
        &self,
        provider: &Arc<dyn AiProvider>,
        model_id: &ModelId,
        options: LoadOptions,
        policy: ModelLoadPolicy,
        auto_unload_on_switch: bool,
        active_other_models: &[ModelId],
        cancel: CancellationToken,
        on_load_start: F,
    ) -> Result<ModelEnsureOutcome, ModelSwitchError>
    where
        F: FnOnce() + Send,
    {
        if cancel.is_cancelled() {
            return Err(ModelSwitchError::Provider(ProviderError::Cancelled));
        }

        let Some(lifecycle) = provider.as_model_lifecycle() else {
            return Ok(ModelEnsureOutcome::AlreadyReady);
        };

        self.coordinate_load(
            provider,
            lifecycle,
            model_id,
            options,
            policy,
            auto_unload_on_switch,
            active_other_models,
            false,
            cancel,
            on_load_start,
        )
        .await
    }

    /// Explicitly loads `model_id` for UI Load controls while still preventing active-stream conflicts.
    #[expect(
        clippy::too_many_arguments,
        reason = "Explicit policy, residency, and active-stream conflict parameters preserve a clear flat service contract"
    )]
    pub async fn load_model(
        &self,
        provider: &Arc<dyn AiProvider>,
        model_id: &ModelId,
        options: LoadOptions,
        policy: ModelLoadPolicy,
        auto_unload_on_switch: bool,
        active_other_models: &[ModelId],
        cancel: CancellationToken,
    ) -> Result<ModelEnsureOutcome, ModelSwitchError> {
        if cancel.is_cancelled() {
            return Err(ModelSwitchError::Provider(ProviderError::Cancelled));
        }

        let Some(lifecycle) = provider.as_model_lifecycle() else {
            return Err(ModelSwitchError::Provider(ProviderError::Unsupported {
                capability: "model_lifecycle",
            }));
        };

        self.coordinate_load(
            provider,
            lifecycle,
            model_id,
            options,
            policy,
            auto_unload_on_switch,
            active_other_models,
            true,
            cancel,
            || {},
        )
        .await
    }

    /// Explicitly unloads one model (or all models when `None`) unless an active stream depends on it.
    pub async fn unload_model(
        &self,
        provider: &Arc<dyn AiProvider>,
        model_id: Option<&ModelId>,
        active_models: &[ModelId],
        cancel: CancellationToken,
    ) -> Result<(), ModelSwitchError> {
        if cancel.is_cancelled() {
            return Err(ModelSwitchError::Provider(ProviderError::Cancelled));
        }

        let Some(lifecycle) = provider.as_model_lifecycle() else {
            return Err(ModelSwitchError::Provider(ProviderError::Unsupported {
                capability: "model_lifecycle",
            }));
        };

        let _guard = self.acquire_provider_lock(provider.id(), &cancel).await?;

        match model_id {
            Some(target) if active_models.contains(target) => {
                return Err(ModelSwitchError::UnloadConflict {
                    active_models: vec![target.clone()],
                    model_id: Some(target.clone()),
                });
            }
            None if !active_models.is_empty() => {
                return Err(ModelSwitchError::UnloadConflict {
                    active_models: active_models.to_vec(),
                    model_id: None,
                });
            }
            _ => {}
        }

        lifecycle
            .unload_model(model_id, cancel)
            .await
            .map_err(ModelSwitchError::UnloadFailed)
    }

    /// Serialized unload followed by load of `model_id` under the provider's lifecycle lock.
    ///
    /// Aborts immediately if an active stream uses `model_id` or if `unload_model` fails,
    /// guaranteeing the model is never silently left unloaded or falsely marked reloaded.
    pub async fn reload_model(
        &self,
        provider: &Arc<dyn AiProvider>,
        model_id: &ModelId,
        options: LoadOptions,
        active_models: &[ModelId],
        cancel: CancellationToken,
    ) -> Result<ModelEnsureOutcome, ModelSwitchError> {
        let Some(lifecycle) = provider.as_model_lifecycle() else {
            return Err(ModelSwitchError::Provider(ProviderError::Unsupported {
                capability: "model lifecycle",
            }));
        };

        let _guard = self.acquire_provider_lock(provider.id(), &cancel).await?;

        if active_models.iter().any(|active| active == model_id) {
            return Err(ModelSwitchError::ActiveStreamConflict {
                active_models: vec![model_id.clone()],
                requested: model_id.clone(),
            });
        }

        let status = provider.health_check(cancel.clone()).await?;
        let mut unloaded_models = Vec::new();
        if is_model_loaded(&status, model_id) {
            lifecycle
                .unload_model(Some(model_id), cancel.clone())
                .await
                .map_err(ModelSwitchError::UnloadFailed)?;
            unloaded_models.push(model_id.clone());
        }

        match lifecycle.load_model(model_id, options, cancel).await {
            Ok(()) => Ok(ModelEnsureOutcome::Loaded { unloaded_models }),
            Err(ProviderError::Cancelled) => {
                Err(ModelSwitchError::Provider(ProviderError::Cancelled))
            }
            Err(cause) => Err(ModelSwitchError::LoadFailed {
                target: model_id.clone(),
                cause,
                previous_model: None,
                previous_restored: false,
            }),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Internal load coordinator keeps policy, lifecycle, and load-start hook explicit"
    )]
    async fn coordinate_load<F>(
        &self,
        provider: &Arc<dyn AiProvider>,
        lifecycle: &dyn ModelLifecycle,
        model_id: &ModelId,
        options: LoadOptions,
        policy: ModelLoadPolicy,
        auto_unload_on_switch: bool,
        active_other_models: &[ModelId],
        allow_manual_load: bool,
        cancel: CancellationToken,
        on_load_start: F,
    ) -> Result<ModelEnsureOutcome, ModelSwitchError>
    where
        F: FnOnce() + Send,
    {
        let _guard = self.acquire_provider_lock(provider.id(), &cancel).await?;

        let status = provider.health_check(cancel.clone()).await?;
        if is_model_loaded(&status, model_id) {
            return Ok(ModelEnsureOutcome::AlreadyReady);
        }

        let conflicting_active: Vec<ModelId> = active_other_models
            .iter()
            .filter(|active| *active != model_id)
            .cloned()
            .collect();

        if !conflicting_active.is_empty() && has_stream_conflict(policy, &status) {
            return Err(ModelSwitchError::ActiveStreamConflict {
                active_models: conflicting_active,
                requested: model_id.clone(),
            });
        }

        if !allow_manual_load && matches!(policy, ModelLoadPolicy::ManualOnly) {
            return Err(ModelSwitchError::ManualLoadRequired {
                model_id: model_id.clone(),
            });
        }

        on_load_start();

        let mut unloaded_models = Vec::new();
        if matches!(policy, ModelLoadPolicy::SingleActiveAutoUnload) && auto_unload_on_switch {
            let loaded_others: Vec<ModelId> = status
                .loaded_models
                .iter()
                .filter(|loaded| &loaded.model_id != model_id)
                .map(|loaded| loaded.model_id.clone())
                .collect();

            for prev in loaded_others {
                lifecycle
                    .unload_model(Some(&prev), cancel.clone())
                    .await
                    .map_err(ModelSwitchError::UnloadFailed)?;
                unloaded_models.push(prev);
            }
        }

        let previous_model = unloaded_models.last().cloned();
        match lifecycle
            .load_model(model_id, options, cancel.clone())
            .await
        {
            Ok(()) => Ok(ModelEnsureOutcome::Loaded { unloaded_models }),
            Err(cause) => {
                if matches!(cause, ProviderError::Cancelled) && previous_model.is_none() {
                    return Err(ModelSwitchError::Provider(ProviderError::Cancelled));
                }

                let previous_restored = match previous_model.as_ref() {
                    Some(prev)
                        if !cancel.is_cancelled() && !matches!(cause, ProviderError::Cancelled) =>
                    {
                        lifecycle
                            .load_model(prev, LoadOptions::default(), cancel)
                            .await
                            .is_ok()
                    }
                    _ => false,
                };

                Err(ModelSwitchError::LoadFailed {
                    target: model_id.clone(),
                    cause,
                    previous_model,
                    previous_restored,
                })
            }
        }
    }

    async fn acquire_provider_lock(
        &self,
        provider_id: &ProviderId,
        cancel: &CancellationToken,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>, ModelSwitchError> {
        let mutex = {
            let mut map = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(
                map.entry(provider_id.clone())
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };

        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(ModelSwitchError::Provider(ProviderError::Cancelled)),
            guard = mutex.lock_owned() => Ok(guard),
        }
    }
}

fn is_model_loaded(status: &ProviderStatus, model_id: &ModelId) -> bool {
    status
        .loaded_models
        .iter()
        .any(|loaded| &loaded.model_id == model_id)
}

fn has_stream_conflict(policy: ModelLoadPolicy, status: &ProviderStatus) -> bool {
    matches!(policy, ModelLoadPolicy::SingleActiveAutoUnload)
        || status
            .max_loaded_models
            .is_some_and(|max| max <= 1 || status.loaded_models.len() >= max as usize)
}

fn format_model_list(models: &[ModelId]) -> String {
    models
        .iter()
        .map(ModelId::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_unload_conflict(active_models: &[ModelId], target: Option<&ModelId>) -> String {
    match target {
        Some(model) => format!(
            "cannot unload model '{model}' while active stream(s) are using it ({})",
            format_model_list(active_models)
        ),
        None => format!(
            "cannot unload all models while active stream(s) are running on {}",
            format_model_list(active_models)
        ),
    }
}

fn format_load_failed(
    target: &ModelId,
    cause: &ProviderError,
    previous_model: Option<&ModelId>,
    previous_restored: bool,
) -> String {
    match previous_model {
        Some(prev) if previous_restored => {
            format!("failed to load model '{target}' ({cause}); restored previous model '{prev}'")
        }
        Some(prev) => format!(
            "failed to load model '{target}' ({cause}); failed to restore previous model '{prev}'"
        ),
        None => format!("failed to load model '{target}': {cause}"),
    }
}
