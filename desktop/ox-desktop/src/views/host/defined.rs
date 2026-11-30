//! Defined projects in the sidebar: pinning and editing from a group header or a thread,
//! and taking the host's answer.
use super::*;
use ox_desk_core::host_protocol::{Project, ProjectEdit};
use std::path::Path;

impl Host {
    /// The defined project that owns `folder` on this host, when the host defines projects.
    pub(super) fn defined_owner(&self, folder: &Path) -> Option<&Project> {
        let defined = self.discovery.defined.as_ref()?;
        ox_desk_core::projects::owner(&defined.projects, folder)
    }

    /// Take the projects the host reported after an edit made anywhere in this window.
    pub(crate) fn take_defined(&mut self, projects: Vec<Project>, cx: &mut Context<Self>) {
        self.discovery.defined_request = self.discovery.defined_request.wrapping_add(1);
        if let Some(defined) = &mut self.discovery.defined
            && defined.projects != projects
        {
            defined.projects = projects;
            self.discovery.revision += 1;
            self.fleet_tree.revision = u64::MAX;
            cx.notify();
        }
    }

    /// Read the defined projects again: the phone or another window may have changed them.
    pub(super) fn refresh_defined(&mut self, cx: &mut Context<Self>) {
        if self.discovery.defined.is_none() {
            return;
        }
        self.discovery.defined_request = self.discovery.defined_request.wrapping_add(1);
        let request = self.discovery.defined_request;
        let link = self.link.clone();
        let task = cx.background_spawn(async move { link.defined_projects() });
        cx.spawn(async move |this, cx| {
            if let Ok(Some(defined)) = task.await {
                let _ = this.update(cx, |s, cx| {
                    if s.discovery.defined_request == request {
                        s.take_defined(defined.projects, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Send an edit to this host. The answer updates this sidebar and the Projects page;
    /// a refusal shows the host's sentence in the sidebar message.
    pub(super) fn edit_defined(&mut self, edit: ProjectEdit, cx: &mut Context<Self>) {
        let link = self.link.clone();
        let host = link.remote().map(|h| h.id.clone());
        let workspace = self.workspace.clone();
        let task = cx.background_spawn(async move { link.edit_project(edit) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            match result {
                Ok(projects) => {
                    let shared = workspace.as_ref().is_some_and(|ws| {
                        ws.update(cx, |ws, cx| ws.defined_changed(&host, projects.clone(), cx))
                            .is_ok()
                    });
                    if !shared {
                        let _ = this.update(cx, |s, cx| s.take_defined(projects, cx));
                    }
                }
                Err(error) => {
                    let _ = this.update(cx, |s, cx| {
                        s.message = Some(error.to_string());
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// Defined project groups as rendered, for Move up and Move down.
    pub(super) fn ordered_defined(&self) -> Vec<(String, Vec<PathBuf>)> {
        self.catalog
            .iter()
            .filter_map(|entry| match entry {
                CatalogEntry::Defined { id, folders, .. } => Some((id.clone(), folders.clone())),
                _ => None,
            })
            .collect()
    }

    /// Open the project editor for a defined project, or for a new one with `folders`.
    pub(super) fn open_project_editor(
        &mut self,
        project: Option<Project>,
        folders: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let Some(defined) = &self.discovery.defined else {
            return;
        };
        let host = self.link.remote().map(|h| h.id.clone());
        let target = crate::views::project_editor::Target {
            link: self.link.clone(),
            host_name: self
                .link
                .remote()
                .map_or_else(|| "This computer".to_owned(), |h| h.name.clone()),
            routes: defined.routes.clone(),
            worker_rules: defined.worker_rules,
            others: defined.projects.clone(),
        };
        let workspace = self.workspace.clone();
        let this = cx.weak_entity();
        let saved = move |projects: Vec<Project>, cx: &mut App| {
            let shared = workspace.as_ref().is_some_and(|ws| {
                ws.update(cx, |ws, cx| ws.defined_changed(&host, projects.clone(), cx))
                    .is_ok()
            });
            if !shared {
                let _ = this.update(cx, |s, cx| s.take_defined(projects, cx));
            }
        };
        let mode = match project {
            Some(project) => crate::views::project_editor::Mode::Edit(Box::new(project)),
            None => crate::views::project_editor::Mode::New(folders),
        };
        self.message = crate::views::project_editor::open(target, mode, saved, cx).err();
        cx.notify();
    }

    /// The context menu entries an unassigned thread gets for the folder it ran in.
    pub(super) fn unassigned_menu(
        mut menu: gpui_component::menu::PopupMenu,
        host: WeakEntity<Self>,
        folder: PathBuf,
        projects: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<gpui_component::menu::PopupMenu>,
    ) -> gpui_component::menu::PopupMenu {
        let make = host.clone();
        let made = folder.clone();
        menu = menu.separator().item(
            crate::kit::menu_item("Make project from this folder").on_click(move |_, _, cx| {
                let _ = make.update(cx, |s, cx| {
                    s.edit_defined(crate::defined::from_folder(&made), cx)
                });
            }),
        );
        if projects.is_empty() {
            return menu;
        }
        menu.submenu("Add folder to project", window, cx, move |mut sub, _, _| {
            for (id, name) in &projects {
                let host = host.clone();
                let folder = folder.clone();
                let id = id.clone();
                sub = sub.item(crate::kit::menu_item(name.clone()).on_click(move |_, _, cx| {
                    let _ = host.update(cx, |s, cx| {
                        let edit = s
                            .discovery
                            .defined
                            .as_ref()
                            .and_then(|d| d.find(&id))
                            .map(|p| crate::defined::add_folders(p, std::slice::from_ref(&folder)));
                        match edit {
                            Some(Ok(edit)) => s.edit_defined(edit, cx),
                            Some(Err(error)) => {
                                s.message = Some(error);
                                cx.notify();
                            }
                            None => (),
                        }
                    });
                }));
            }
            sub
        })
    }
}
