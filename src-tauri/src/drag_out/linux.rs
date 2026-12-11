use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::prelude::{DragContextExtManual, ObjectExt, PixbufLoaderExt, WidgetExt};
use gtk::{gdk, gdk_pixbuf, TargetEntry, TargetFlags, TargetList};
use tauri::WebviewWindow;
use url::Url;

use crate::core::Result;

/// GTK requests the file data after the drop begins, so keep the provider until drag-end.
pub(super) fn start_drag_files(
    window: &WebviewWindow,
    paths: Vec<PathBuf>,
    preview_png: Option<Vec<u8>>,
) -> Result<()> {
    let uris = paths
        .into_iter()
        .map(|path| Url::from_file_path(path).map(String::from))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|()| anyhow::anyhow!("invalid file path for GTK drag"))?;
    let window = window.gtk_window().map_err(anyhow::Error::from)?;
    let targets = TargetList::new(&[TargetEntry::new("text/uri-list", TargetFlags::empty(), 0)]);

    let data_handler = window.connect_drag_data_get(move |_, _, data, _, _| {
        let uris: Vec<_> = uris.iter().map(String::as_str).collect();
        data.set_uris(&uris);
    });
    let handlers = Rc::new(RefCell::new(vec![data_handler]));
    let cleanup = Rc::clone(&handlers);
    let end_handler = window.connect_drag_end(move |widget, _| {
        for id in cleanup.borrow_mut().drain(..) {
            widget.disconnect(id);
        }
    });
    handlers.borrow_mut().push(end_handler);

    let drag = window.drag_begin_with_coordinates(&targets, gdk::DragAction::COPY, 1, None, -1, -1);
    let Some(drag) = drag else {
        for id in handlers.borrow_mut().drain(..) {
            window.disconnect(id);
        }
        return Err(anyhow::anyhow!("GTK file drag could not start").into());
    };

    if let Some(bytes) = preview_png {
        let loader = gdk_pixbuf::PixbufLoader::new();
        if loader.write(&bytes).and_then(|()| loader.close()).is_ok() {
            if let Some(icon) = loader.pixbuf() {
                drag.drag_set_icon_pixbuf(&icon, 0, 0);
            }
        }
    }
    Ok(())
}
