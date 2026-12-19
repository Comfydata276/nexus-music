use crate::{pages::december::Content, ui};

pub(super) fn install(view: &ui::View<'_>, _old: Option<&Content>, _next: Option<&Content>) {
    view.set_december(ui::DecemberPage::default());
}

#[cfg(test)]
mod tests;
