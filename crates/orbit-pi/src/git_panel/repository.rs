//! Repository selection for the local Git page.

use std::path::{Path, PathBuf};

use gpui::{div, prelude::*, AnyElement, ClickEvent, Context, PathPromptOptions, Window};

use super::GitPanel;
use crate::git;
use crate::theme::tokens::{DynamicSpacing, TextSize};
use crate::theme::Theme;
use crate::ui::button::{Button, ButtonVariant};
use crate::ui::prelude::TipExt;
use crate::watch::WorkspaceWatcher;

#[derive(Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(transparent)]
pub(super) struct RepositoryChoices(std::collections::BTreeMap<PathBuf, PathBuf>);

fn store_path() -> PathBuf {
    crate::platform::home_dir().join(".orbit-pi/git-repositories.json")
}

impl RepositoryChoices {
    pub(super) fn load() -> Self {
        if cfg!(test) {
            return Self::default();
        }
        std::fs::read(store_path())
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    fn get(&self, workspace: &Path) -> Option<&Path> {
        self.0
            .get(workspace)
            .map(PathBuf::as_path)
            .filter(|root| root.is_absolute())
    }

    fn set(&mut self, workspace: PathBuf, root: Option<PathBuf>) {
        if let Some(root) = root {
            self.0.insert(workspace, root);
        } else {
            self.0.remove(&workspace);
        }
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|err| err.to_string())?;
        crate::subagent_file::write_atomic(path, &bytes)
    }
}

/// A saved working-tree root must still be that exact checkout. If its Git
/// metadata is removed, Git might otherwise walk into an enclosing checkout.
fn resolve(workspace: &Path, chosen: Option<&Path>) -> Result<PathBuf, String> {
    let root = git::working_tree_root(chosen.unwrap_or(workspace))?;
    if chosen.is_some_and(|chosen| chosen != root) {
        return Err(tr!("git_panel.repo_choice_invalid"));
    }
    Ok(root)
}

impl GitPanel {
    pub(super) fn chosen_repository(&self) -> Option<&Path> {
        self.chosen_repository_for(self.workspace.as_deref()?)
    }

    pub(crate) fn chosen_repository_for(&self, workspace: &Path) -> Option<&Path> {
        self.repository_choices.get(workspace)
    }

    pub(super) fn load_repository(&mut self, cx: &mut Context<Self>) {
        if self.repo_loading || self.init_busy {
            return;
        }
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        let chosen = self.chosen_repository().map(Path::to_path_buf);
        self.repo_loading = true;
        cx.notify();
        self.spawn_data(
            cx,
            move || {
                let root = resolve(&workspace, chosen.as_deref())?;
                let watcher = if workspace == root {
                    None
                } else {
                    WorkspaceWatcher::start(&root)
                };
                Ok((root, watcher))
            },
            |panel, result, cx| {
                panel.repo_loading = false;
                match result {
                    Ok((root, watcher)) => {
                        if panel.repository.as_ref() != Some(&root) {
                            if panel.repository.is_some() {
                                panel.clear_repository(cx);
                            }
                            panel.repository = Some(root.clone());
                            panel.review.update(cx, |pane, cx| pane.set_workspace(Some(root), cx));
                        }
                        if panel.open {
                            panel.repo_watcher = watcher;
                            panel.review.update(cx, |pane, cx| pane.show_review(cx));
                            panel.refresh_all(cx);
                        }
                        panel.not_a_repo = false;
                    }
                    Err(_) => {
                        if panel.repository.is_some() {
                            panel.clear_repository(cx);
                        }
                        panel.not_a_repo = true;
                    }
                }
                cx.notify();
            },
        );
    }

    pub(crate) fn repository_dirty(&self) -> bool {
        self.open
            && self
                .repo_watcher
                .as_ref()
                .is_some_and(WorkspaceWatcher::take_dirty)
    }

    fn choose_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.repo_picker_open
            || self.repo_saving
            || self.repo_loading
            || self.init_busy
            || self.workspace.is_none()
        {
            return;
        }
        self.repo_picker_open = true;
        self.repo_choice_error = None;
        let generation = self.repo_generation;
        let origin = window.window_handle();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let receiver = cx.update(|app| {
                app.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(tr!("git_panel.choose_repo").into()),
                })
            });
            let folder = match receiver {
                Ok(receiver) => match receiver.await {
                    Ok(Ok(Some(paths))) => paths.into_iter().next(),
                    _ => None,
                },
                Err(_) => None,
            };
            let result = if let Some(folder) = folder {
                Some(
                    cx.background_executor()
                        .spawn(async move { git::working_tree_root(&folder) })
                        .await,
                )
            } else {
                None
            };
            // The app can outlive this window. Finish the matching picker on
            // the panel first, then try to restore focus in the origin window.
            let focus = this
                .update(cx, |panel, cx| {
                    if panel.repo_generation != generation {
                        return None;
                    }
                    panel.repo_picker_open = false;
                    if panel.open {
                        match result {
                            Some(Ok(root)) => panel.save_repository_choice(Some(root), cx),
                            Some(Err(err)) => {
                                panel.repo_choice_error = Some(format!(
                                    "{}\n{err}",
                                    tr!("git_panel.repo_choice_invalid")
                                ));
                            }
                            None => {}
                        }
                    }
                    cx.notify();
                    panel.open.then(|| panel.repo_choose_focus.clone())
                })
                .ok()
                .flatten();
            if let Some(focus) = focus {
                let _ = cx.update_window(origin, |_, window, _| window.focus(&focus));
            }
        })
        .detach();
    }

    fn save_repository_choice(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        if self.repo_saving || self.init_busy || self.repo_picker_open {
            return;
        }
        let mut choices = self.repository_choices.clone();
        choices.set(workspace.clone(), root);
        self.repo_saving = true;
        self.repo_choice_error = None;
        cx.notify();
        // Only one save at a time. The captured workspace owns this explicit
        // choice even if the user moves to another session during the write.
        cx.spawn(async move |this, cx| {
            let (choices, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = choices.save(&store_path());
                    (choices, result)
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.repo_saving = false;
                let still_here = panel.workspace.as_ref() == Some(&workspace);
                match result {
                    Ok(()) => {
                        panel.repository_choices = choices;
                        if still_here {
                            panel.clear_repository(cx);
                            if panel.open {
                                panel.load_repository(cx);
                            }
                        }
                    }
                    Err(err) if still_here => panel.repo_choice_error = Some(format!(
                        "{}\n{err}", tr!("git_panel.repo_choice_save_failed")
                    )),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn repository_bar(&self, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        let path = self.repository.as_deref().or_else(|| self.chosen_repository());
        let label = path.map(|path| tr!("git_panel.repository_path", path = path.display()));
        let busy = self.repo_picker_open || self.repo_saving || self.init_busy;
        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(DynamicSpacing::Base04.px(&theme));
        if !self.not_a_repo || self.chosen_repository().is_some() {
            actions = actions.child(self.choose_button(theme, cx));
        }
        if self.chosen_repository().is_some() {
            actions = actions.child(
                Button::new("git-reset-repository", ButtonVariant::Ghost)
                    .label(tr!("git_panel.reset_repo"))
                    .focus(&self.repo_reset_focus)
                    .disabled(busy)
                    .on_click(&theme, cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.save_repository_choice(None, cx);
                    })),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(DynamicSpacing::Base04.px(&theme))
            .px(DynamicSpacing::Base12.px(&theme))
            .py(DynamicSpacing::Base04.px(&theme))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(DynamicSpacing::Base08.px(&theme))
                    .children(label.map(|label| {
                        div()
                            .id("git-repository-path")
                            .min_w_0()
                            .truncate()
                            .text_size(TextSize::Small.px(&theme))
                            .text_color(theme.text_secondary)
                            .tip(label.clone())
                            .child(label)
                    }))
                    .child(actions),
            )
            .children(self.repo_choice_error.as_ref().map(|error| {
                div()
                    .text_color(theme.error)
                    .text_size(TextSize::Small.px(&theme))
                    .child(error.clone())
            }))
            .into_any_element()
    }

    pub(super) fn choose_button(&self, theme: Theme, cx: &mut Context<Self>) -> AnyElement {
        Button::new("git-choose-repository", ButtonVariant::Secondary)
            .label(tr!("git_panel.choose_repo"))
            .focus(&self.repo_choose_focus)
            .loading(self.repo_picker_open || self.repo_saving)
            .disabled(self.init_busy || self.repo_loading || self.workspace.is_none())
            .on_click(&theme, cx.listener(|this, _: &ClickEvent, window, cx| {
                this.choose_repository(window, cx);
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_choices_persist_per_workspace_and_reset_independently() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("parent");
        let second = temp.path().join("other");
        let linked = temp.path().join("linked");
        let path = temp.path().join("choices.json");
        let mut choices = RepositoryChoices::default();
        choices.set(first.clone(), Some(first.join("nested")));
        choices.set(second.clone(), Some(linked.clone()));
        choices.save(&path).unwrap();
        let mut loaded: RepositoryChoices = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(loaded.get(&first), Some(first.join("nested").as_path()));
        loaded.set(first.clone(), None);
        loaded.save(&path).unwrap();
        let loaded: RepositoryChoices = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(loaded.get(&first), None);
        assert_eq!(loaded.get(&second), Some(linked.as_path()));
    }

    #[test]
    fn a_linked_worktree_resolves_to_its_own_root() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().canonicalize().unwrap();
        let main = parent.join("main");
        let linked = parent.join("linked");
        std::fs::create_dir(&main).unwrap();
        git::init_repository(&main).unwrap();
        git::run_git(
            &main,
            &[
                "-c", "user.name=Orbit Test", "-c", "user.email=orbit@example.test",
                "-c", "commit.gpgsign=false", "commit", "--allow-empty", "-m", "initial",
            ],
        )
        .unwrap();
        let output = git::command(&main)
            .args(["worktree", "add", "--detach"])
            .arg(&linked)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        let nested = linked.join("nested");
        std::fs::create_dir(&nested).unwrap();
        assert!(linked.join(".git").is_file());
        let linked = git::working_tree_root(&linked).unwrap();
        assert!(resolve(&parent, None).is_err());
        assert_eq!(git::working_tree_root(&nested).unwrap(), linked);
        assert_eq!(resolve(&parent, Some(&linked)).unwrap(), linked);
        assert_ne!(git::working_tree_root(&main).unwrap(), linked);
        std::fs::write(linked.join("linked-change.txt"), "linked change\n").unwrap();
        git::stage_all(&linked).unwrap();
        assert_eq!(
            git::run_git(&linked, &["ls-files"]).unwrap(),
            "linked-change.txt"
        );
        assert!(git::run_git(&main, &["ls-files"]).unwrap().is_empty());
    }

    #[test]
    fn staging_after_selected_metadata_disappears_leaves_parent_index_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("parent");
        let nested = parent.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        git::init_repository(&parent).unwrap();
        git::init_repository(&nested).unwrap();
        let parent = git::working_tree_root(&parent).unwrap();
        let nested = git::working_tree_root(&nested).unwrap();
        let selected = resolve(&parent, Some(&nested)).unwrap();
        std::fs::write(selected.join("change.txt"), "nested change\n").unwrap();
        git::stage_all(&selected).unwrap();
        assert_eq!(
            git::run_git(&selected, &["ls-files"]).unwrap(),
            "change.txt"
        );

        std::fs::rename(selected.join(".git"), temp.path().join("old-git-dir")).unwrap();
        // The old invocation could still discover a live checkout from this cwd.
        assert_eq!(git::working_tree_root(&selected).unwrap(), parent);
        assert!(git::stage_all(&selected).is_err());
        assert!(git::run_git(&parent, &["ls-files"]).unwrap().is_empty());
    }

    #[test]
    fn missing_saved_root_never_falls_back_to_enclosing_repository() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let nested = root.join("nested");
        std::fs::create_dir(&nested).unwrap();
        git::init_repository(&root).unwrap();
        let root = git::working_tree_root(&root).unwrap();
        assert_eq!(resolve(&nested, None).unwrap(), root);
        assert!(resolve(&root, Some(&nested)).is_err());
    }
}
