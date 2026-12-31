//! The `settings/*` methods of the front: one setting read or set, all of them listed, one taken out of a file.

use runstav::methods::settings::{
    GetParams, Got, LIST_DEFAULT_LIMIT, LIST_MAX_LIMIT, Layer, ListAnswer, ListParams, SetDone,
    SetParams, UnsetParams,
};
use runstav::wire::Error;

use super::{Front, settings_internal, settings_refused};

impl Front {
    /// `settings/get`: a setting's value in effect, its source, and every level that sets it.
    pub(crate) async fn settings_get(&self, p: GetParams) -> Result<Got, Error> {
        let settings = self.settings.clone();
        let key = p.key.into_inner();
        let folder = p.project.map(|f| std::path::PathBuf::from(f.into_inner()));
        let k = key.clone();
        let e = crate::clock::blocking(move |b| settings.explain(b, &k, folder.as_deref()))
            .await
            .map_err(settings_internal)?
            .map_err(settings_refused)?;
        Ok(Got {
            key,
            value: e.value,
            from: e.from,
            layers: e
                .layers
                .into_iter()
                .map(|l| Layer {
                    level: l.level.to_owned(),
                    value: l.value,
                    file: l.file.map(|f| f.display().to_string()),
                })
                .collect(),
        })
    }

    /// `settings/set`: a value into one level's file, then the hub reads its files again.
    pub(crate) async fn settings_set(&self, p: SetParams) -> Result<SetDone, Error> {
        let settings = self.settings.clone();
        let key = p.key.into_inner();
        let folder = p.project.map(|f| std::path::PathBuf::from(f.into_inner()));
        let (k, v, level) = (key.clone(), p.value.0, p.level.clone());
        let file = crate::clock::blocking(move |b| {
            settings.set_level(b, &k, v, &level, folder.as_deref())
        })
        .await
        .map_err(settings_internal)?
        .map_err(settings_refused)?;
        self.refresh_settings().await;
        Ok(SetDone {
            key,
            level: p.level,
            file: file.display().to_string(),
        })
    }

    /// `settings/list`: a page of every setting with what each level says.
    pub(crate) async fn settings_list(&self, p: ListParams) -> Result<ListAnswer, Error> {
        let settings = self.settings.clone();
        let project = p.project.map(|f| f.into_inner());
        let scope = format!("settings/list {}", project.as_deref().unwrap_or_default());
        let page = runstav::page::Page::resolve(
            p.limit,
            p.cursor.as_ref(),
            LIST_DEFAULT_LIMIT,
            LIST_MAX_LIMIT,
            &scope,
        )?;
        let folder = project.map(std::path::PathBuf::from);
        let (rows, problems) = crate::clock::blocking(move |b| settings.list(b, folder.as_deref()))
            .await
            .map_err(settings_internal)?
            .map_err(settings_refused)?;
        let (settings, page) = runstav::page::page_vec(rows, &page, &scope, |r| r.key.clone())?;
        Ok(ListAnswer {
            settings,
            problems,
            page,
        })
    }

    /// `settings/unset`: a key out of one level's file, then the hub reads its files again.
    pub(crate) async fn settings_unset(&self, p: UnsetParams) -> Result<SetDone, Error> {
        let settings = self.settings.clone();
        let key = p.key.into_inner();
        let folder = p.project.map(|f| std::path::PathBuf::from(f.into_inner()));
        let (k, level) = (key.clone(), p.level.clone());
        let file =
            crate::clock::blocking(move |b| settings.unset_level(b, &k, &level, folder.as_deref()))
                .await
                .map_err(settings_internal)?
                .map_err(settings_refused)?;
        self.refresh_settings().await;
        Ok(SetDone {
            key,
            level: p.level,
            file: file.display().to_string(),
        })
    }
}
