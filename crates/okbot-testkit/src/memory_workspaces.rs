//! An in-memory [`WorkspaceStore`].

use std::sync::{Arc, Mutex};

use okbot_core::{
    Clock, Decision, NewWorkItem, Priority, WorkChange, WorkEvent, WorkItem, WorkStatus, Workspace,
    WorkspaceError, WorkspaceStore, async_trait,
};

/// A [`WorkspaceStore`] kept in memory, for runtime tests: ids are `w-<n>`, subtasks and
/// projects are not checked.
pub struct MemoryWorkspaces {
    workspaces: Mutex<Vec<Workspace>>,
    items: Mutex<Vec<(String, WorkItem)>>,
    decisions: Mutex<Vec<(String, Decision)>>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for MemoryWorkspaces {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryWorkspaces").finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl MemoryWorkspaces {
    /// An empty store reading time from `clock`.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            workspaces: Mutex::new(Vec::new()),
            items: Mutex::new(Vec::new()),
            decisions: Mutex::new(Vec::new()),
            clock,
        }
    }

    /// Every workspace record.
    pub fn all(&self) -> Vec<Workspace> {
        lock(&self.workspaces).clone()
    }
}

#[async_trait]
impl WorkspaceStore for MemoryWorkspaces {
    async fn workspaces(&self) -> Result<Vec<Workspace>, WorkspaceError> {
        Ok(self.all())
    }

    async fn save_workspace(&self, workspace: &Workspace) -> Result<(), WorkspaceError> {
        let mut all = lock(&self.workspaces);
        all.retain(|w| w.room != workspace.room);
        all.push(workspace.clone());
        Ok(())
    }

    async fn items(&self, workspace: &Workspace) -> Result<Vec<WorkItem>, WorkspaceError> {
        let mut out: Vec<WorkItem> = lock(&self.items)
            .iter()
            .filter(|(w, _)| *w == workspace.id)
            .map(|(_, i)| i.clone())
            .collect();
        out.reverse();
        Ok(out)
    }

    async fn create_item(
        &self,
        workspace: &Workspace,
        by: &str,
        new: NewWorkItem,
    ) -> Result<WorkItem, WorkspaceError> {
        if new.title.trim().is_empty() {
            return Err(WorkspaceError::Invalid("the item needs a title".into()));
        }
        let now = self.clock.now();
        let mut items = lock(&self.items);
        let item = WorkItem {
            id: format!("w-{}", items.len() + 1),
            title: new.title,
            description: new.description,
            status: new.status.unwrap_or(WorkStatus::Todo),
            progress: None,
            priority: new.priority.unwrap_or(Priority::Normal),
            assignees: new.assignees,
            due: new.due,
            starts: new.starts,
            parent: new.parent,
            project: new.project,
            labels: new.labels,
            spec: None,
            author: by.to_string(),
            created: now,
            updated: now,
            history: vec![WorkEvent {
                at: now,
                by: by.to_string(),
                text: "created".into(),
            }],
        };
        items.push((workspace.id.clone(), item.clone()));
        Ok(item)
    }

    async fn update_item(
        &self,
        workspace: &Workspace,
        id: &str,
        by: &str,
        change: WorkChange,
    ) -> Result<WorkItem, WorkspaceError> {
        let now = self.clock.now();
        let mut items = lock(&self.items);
        let (_, item) = items
            .iter_mut()
            .find(|(w, i)| *w == workspace.id && i.id == id)
            .ok_or_else(|| WorkspaceError::NotFound(format!("no item `{id}`")))?;
        if let Some(v) = change.title {
            item.title = v;
        }
        if let Some(v) = change.description {
            item.description = v;
        }
        if let Some(v) = change.status {
            item.status = v;
        }
        if let Some(v) = change.progress {
            item.progress = v;
        }
        if let Some(v) = change.priority {
            item.priority = v;
        }
        if let Some(v) = change.assignees {
            item.assignees = v;
        }
        if let Some(v) = change.due {
            item.due = v;
        }
        if let Some(v) = change.starts {
            item.starts = v;
        }
        if let Some(v) = change.project {
            item.project = v;
        }
        if let Some(v) = change.labels {
            item.labels = v;
        }
        if let Some(v) = change.spec {
            item.spec = v;
        }
        item.updated = now;
        item.history.push(WorkEvent {
            at: now,
            by: by.to_string(),
            text: change.comment.unwrap_or_else(|| "changed".into()),
        });
        Ok(item.clone())
    }

    async fn decisions(&self, workspace: &Workspace) -> Result<Vec<Decision>, WorkspaceError> {
        Ok(lock(&self.decisions)
            .iter()
            .filter(|(w, _)| *w == workspace.id)
            .map(|(_, d)| d.clone())
            .collect())
    }

    async fn add_decision(
        &self,
        workspace: &Workspace,
        decision: Decision,
    ) -> Result<(), WorkspaceError> {
        lock(&self.decisions).push((workspace.id.clone(), decision));
        Ok(())
    }

    async fn delete_item(
        &self,
        workspace: &Workspace,
        id: &str,
        _by: &str,
    ) -> Result<WorkItem, WorkspaceError> {
        let mut items = lock(&self.items);
        let at = items
            .iter()
            .position(|(w, i)| *w == workspace.id && i.id == id)
            .ok_or_else(|| WorkspaceError::NotFound(format!("no item `{id}`")))?;
        let (_, item) = items.remove(at);
        items.retain(|(w, i)| !(*w == workspace.id && i.parent.as_deref() == Some(id)));
        Ok(item)
    }
}
