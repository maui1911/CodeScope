//! Draws what a bot wrote in a message, with the Markdown [`codescope_core::markdown`] reads.

use std::sync::Arc;

use codescope_core::Theme;
use codescope_core::markdown::{Block, Inline};
use gpui::{
    AnyElement, FontStyle, FontWeight, HighlightStyle, IntoElement, ParentElement, SharedString,
    Styled, StyledText, div, px,
};

use crate::theme;

/// One block of a bot's message.
pub(crate) fn block(block: Block, theme: &Arc<Theme>) -> AnyElement {
    match block {
        Block::Paragraph(text) => div().child(inline(text, theme)).into_any_element(),
        Block::Heading(text) => div()
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(px(14.5))
            .child(inline(text, theme))
            .into_any_element(),
        Block::Item { depth, marker, text } => div()
            .flex()
            .flex_row()
            .gap(px(8.0))
            .pl(px(4.0 + 18.0 * depth as f32))
            .child(
                div()
                    .flex_shrink_0()
                    .min_w(px(10.0))
                    .text_color(theme::ink_dim(theme))
                    .child(SharedString::from(marker)),
            )
            .child(div().flex_1().min_w(px(0.0)).child(inline(text, theme)))
            .into_any_element(),
        Block::Code(code) => div()
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(4.0))
            .bg(theme::canvas(theme))
            .font(theme::font_mono())
            .text_size(px(12.0))
            .child(SharedString::from(code))
            .into_any_element(),
        Block::Rule => div().h(px(1.0)).bg(theme::divider(theme)).into_any_element(),
    }
}

fn inline(text: Inline, theme: &Arc<Theme>) -> StyledText {
    let highlights: Vec<_> = text
        .spans
        .into_iter()
        .map(|(range, set)| {
            let style = HighlightStyle {
                font_weight: set.strong.then_some(FontWeight::BOLD),
                font_style: set.emphasis.then_some(FontStyle::Italic),
                background_color: set.code.then(|| theme::frost_10(theme)),
                ..HighlightStyle::default()
            };
            (range, style)
        })
        .collect();
    StyledText::new(text.text).with_highlights(highlights)
}
