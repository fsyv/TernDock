use std::path::PathBuf;

use serde::Deserialize;
use tauri::{Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Selection {
    File,
    Directory,
    SaveFile,
}

#[derive(Deserialize)]
pub struct Filter {
    name: String,
    extensions: Vec<String>,
}

impl Filter {
    pub(crate) fn new(name: &str, extensions: &[&str]) -> Self {
        Self {
            name: name.into(),
            extensions: extensions.iter().map(|value| (*value).into()).collect(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    selection: Selection,
    title: Option<String>,
    default_path: Option<PathBuf>,
    filters: Option<Vec<Filter>>,
    directory_options: Option<DirectoryOptions>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DirectoryOptions {
    preferred_directory: Option<String>,
    secondary_directory: Option<String>,
    fallback_directory: Option<String>,
}

impl Options {
    pub(crate) fn directory(title: &str) -> Self {
        Self {
            selection: Selection::Directory,
            title: Some(title.into()),
            default_path: None,
            filters: None,
            directory_options: None,
        }
    }

    pub(crate) fn open_file(title: &str, directory: PathBuf, filters: Vec<Filter>) -> Self {
        Self {
            selection: Selection::File,
            title: Some(title.into()),
            default_path: Some(directory),
            filters: Some(filters),
            directory_options: None,
        }
    }

    pub(crate) fn save_file(default_path: PathBuf, filters: Vec<Filter>) -> Self {
        Self {
            selection: Selection::SaveFile,
            title: None,
            default_path: Some(default_path),
            filters: Some(filters),
            directory_options: None,
        }
    }

    pub(crate) fn with_title(mut self, title: &str) -> Self {
        self.title = Some(title.into());
        self
    }
}

fn resolve_default(options: &Options) -> Option<PathBuf> {
    let default = options
        .default_path
        .clone()
        .filter(|value| !value.as_os_str().is_empty());
    if matches!(options.selection, Selection::File) {
        return default.or_else(dirs::home_dir);
    }
    let preferred = options.directory_options.as_ref().and_then(|options| {
        [
            options.preferred_directory.as_deref(),
            options.secondary_directory.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .map(PathBuf::from)
        .chain(
            if options.fallback_directory.as_deref() == Some("downloads") {
                dirs::download_dir()
            } else {
                None
            },
        )
        .find(|path| path.is_absolute() && path.is_dir())
    });
    match (default, preferred, &options.selection) {
        (Some(path), Some(directory), Selection::SaveFile)
            if path
                .file_name()
                .is_some_and(|name| name == path.as_os_str()) =>
        {
            Some(directory.join(path))
        }
        (default, preferred, _) => default.or(preferred),
    }
}

#[tauri::command]
pub async fn select_path(
    window: WebviewWindow,
    options: Options,
) -> Result<Option<PathBuf>, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    tauri::async_runtime::spawn_blocking(move || {
        let default = resolve_default(&options);
        let default_title = match options.selection {
            Selection::File => "Select File",
            Selection::Directory => "Select Directory",
            Selection::SaveFile => "Save File",
        };
        let mut dialog = window.dialog().file().set_parent(&window).set_title(
            options
                .title
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| default_title.into()),
        );
        if let Some(path) = default {
            if path.is_dir() {
                dialog = dialog.set_directory(path);
            } else {
                if let Some(parent) = path.parent().filter(|parent| parent.is_dir()) {
                    dialog = dialog.set_directory(parent);
                }
                if !matches!(options.selection, Selection::Directory)
                    && let Some(name) = path.file_name()
                {
                    dialog = dialog.set_file_name(name.to_string_lossy());
                }
            }
        }
        for filter in options.filters.unwrap_or_default() {
            let extensions = filter
                .extensions
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            if !extensions.is_empty() && extensions != ["*"] {
                dialog = dialog.add_filter(filter.name, &extensions);
            }
        }
        let path = match options.selection {
            Selection::File => dialog.blocking_pick_file(),
            Selection::Directory => dialog.blocking_pick_folder(),
            Selection::SaveFile => dialog.blocking_save_file(),
        };
        path.map(|selected| selected.into_path().map_err(|error| error.to_string()))
            .transpose()
    })
    .await
    .map_err(|error| error.to_string())?
}
