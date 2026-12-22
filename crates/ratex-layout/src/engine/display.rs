//! Width-independent display math for hosts that position equation numbers.
use super::{
    layout_expression, layout_node, scaled, sizing_options, style_str_to_math_style, with_provider,
    BoxContent, Color, FallbackGlyphMetrics, LayoutBox, LayoutOptions, ParseNode,
    PublicLayoutOptions,
};

/// Independently renderable body and tags. All dimensions are in em.
#[derive(Debug)]
pub struct DisplayLayout {
    /// Formula without the detached tag column.
    pub body: LayoutBox,
    /// Tags in row order, omitting unnumbered rows.
    pub tags: Vec<EquationTag>,
    /// Suggested minimum horizontal gap between the body and the tag column.
    pub tag_gap: f64,
}

/// A tag for one row of a display.
#[derive(Debug)]
pub struct EquationTag {
    /// Zero-based row index, including skipped rows.
    pub row: usize,
    /// Distance down from the body baseline to the tag baseline, in em.
    pub baseline: f64,
    /// Tag with its own width, height and depth.
    pub layout: LayoutBox,
}

impl DisplayLayout {
    /// Check the shared output budget before converting any part to a display list.
    pub fn validate(&self) -> Result<(), String> {
        let roots = std::iter::once(&self.body)
            .chain(self.tags.iter().map(|tag| &tag.layout))
            .collect();
        crate::resource_limits::combined_cost(roots).map(|_| ())
    }
}

/// Detach a trailing `\tag` or `\tag*`, or the row tags of a single outer
/// array (including `equation` and `align`). Nested or adjacent environments
/// retain their own numbering. The host chooses the available width and alignment.
///
/// Call [`DisplayLayout::validate`] before converting untrusted input with
/// [`crate::to_display_list`]. Use [`crate::layout`] for compact rendering.
pub fn layout_display(nodes: &[ParseNode], options: &PublicLayoutOptions) -> DisplayLayout {
    display(nodes, LayoutOptions::new(options.clone()))
}

/// Like [`layout_display`], sharing one [`crate::layout_with_fallback_provider`]
/// measurement cache across the body and all tags.
pub fn layout_display_with_fallback_provider(
    nodes: &[ParseNode],
    options: &PublicLayoutOptions,
    measure: impl FnMut(char) -> Option<FallbackGlyphMetrics>,
) -> DisplayLayout {
    with_provider(options, measure, |scoped| display(nodes, scoped.clone()))
}

fn display(input: &[ParseNode], original: LayoutOptions) -> DisplayLayout {
    let mut nodes = input;
    let mut options = original.clone();
    // Only wrappers enclosing the entire display can pass through its tag column.
    let mut scale = 1.0;
    loop {
        nodes = match nodes {
            [ParseNode::Color { color, body, .. }] => {
                options = options.with_color(Color::parse(color).unwrap_or(options.color));
                body
            }
            [ParseNode::Sizing { size, body, .. }] => {
                let (inner, ratio) = sizing_options(*size, &options);
                options = inner;
                scale *= ratio;
                body
            }
            [ParseNode::Styling { style, body, .. }] => {
                let style = style_str_to_math_style(style);
                scale *= style.size_multiplier() / options.size_multiplier();
                options = options.with_style(style);
                body
            }
            _ => break,
        };
    }

    let mut tags = Vec::new();
    let mut gap = 0.0;
    let body = match nodes {
        [array @ ParseNode::Array { tags: Some(_), .. }] => {
            let mut body = layout_node(array, &options);
            if let BoxContent::Array {
                row_tags,
                row_heights,
                row_depths,
                offset,
                array_inner_width,
                tag_col_width,
                tag_gap_em,
                ..
            } = &mut body.content
            {
                let mut y = -*offset;
                for (row, tag) in std::mem::take(row_tags).into_iter().enumerate() {
                    y += row_heights[row];
                    if let Some(layout) = tag {
                        tags.push(EquationTag {
                            row,
                            baseline: y * scale,
                            layout: scaled(layout, scale, options.color),
                        });
                    }
                    y += row_depths[row];
                }
                body.width = *array_inner_width;
                gap = std::mem::take(tag_gap_em);
                *tag_col_width = 0.0;
            }
            body
        }
        [body @ .., tag @ ParseNode::Tag { .. }]
            if !body
                .iter()
                .any(|n| matches!(n, ParseNode::Tag { .. } | ParseNode::Cr { .. })) =>
        {
            gap = options.metrics().quad;
            tags.push(EquationTag {
                row: 0,
                baseline: 0.0,
                layout: scaled(layout_node(tag, &options), scale, options.color),
            });
            layout_expression(body, &options, true)
        }
        _ => {
            return DisplayLayout {
                body: layout_expression(input, &original, true),
                tags,
                tag_gap: 0.0,
            }
        }
    };
    DisplayLayout {
        body: scaled(body, scale, options.color),
        tags,
        tag_gap: gap * scale,
    }
}
