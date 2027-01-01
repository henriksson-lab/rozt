//! Icon projection for annotation tools.

use crate::ui_capabilities::ToolCapability as AnnotationTool;
use leptos::prelude::*;

pub(super) fn annotation_tool_icon(tool: AnnotationTool) -> AnyView {
    match tool {
        AnnotationTool::Pan => view! { <span class="tool-glyph">"✋"</span> }.into_any(),
        AnnotationTool::Select => view! { <span class="tool-glyph">"⌖"</span> }.into_any(),
        AnnotationTool::Point => view! {
            <svg class="tool-icon" viewBox="0 0 20 20"><circle cx="10" cy="10" r="3"/></svg>
        }.into_any(),
        AnnotationTool::Rectangle => view! {
            <svg class="tool-icon" viewBox="0 0 20 20"><rect x="4" y="5" width="12" height="10" rx="1"/></svg>
        }.into_any(),
        AnnotationTool::Ellipse => view! {
            <svg class="tool-icon" viewBox="0 0 20 20"><ellipse cx="10" cy="10" rx="7" ry="5"/></svg>
        }.into_any(),
        AnnotationTool::Polygon => view! {
            <svg class="tool-icon" viewBox="0 0 20 20"><path d="M10 2.5 L17 7 L14.5 16 L5.5 16 L3 7 Z"/></svg>
        }.into_any(),
        AnnotationTool::FreehandRegion => view! {
            <svg class="tool-icon" viewBox="0 0 20 20"><path d="M3 13 C2 9 5 5 8 7 C11 9 12 3 16 5 C19 8 17 14 13 16 C9 18 4 16 3 13 Z"/></svg>
        }.into_any(),
        AnnotationTool::Polyline => view! {
            <svg class="tool-icon outline" viewBox="0 0 20 20"><path d="M2 16 L7 7 L11 12 L18 3"/></svg>
        }.into_any(),
        AnnotationTool::FreehandLine => view! {
            <svg class="tool-icon outline" viewBox="0 0 20 20"><path d="M3 13 C2 9 5 5 8 7 C11 9 12 3 16 5 C18 7 18 10 17 12"/></svg>
        }.into_any(),
        AnnotationTool::Profile => view! {
            <svg class="tool-icon outline" viewBox="0 0 20 20">
                <path d="M3 5 V15 M17 5 V15 M3 10 H17 M6 8 V12 M10 8 V12 M14 8 V12"/>
            </svg>
        }.into_any(),
        AnnotationTool::SamArea => view! {
            <svg class="tool-icon outline" viewBox="0 0 20 20"><rect x="2.5" y="3" width="15" height="14" rx="1"/><path d="M2.5 7 V3 H6 M14 3 H17.5 V7 M17.5 13 V17 H14 M6 17 H2.5 V13"/></svg>
        }.into_any(),
        AnnotationTool::SamPositive => view! { <span class="sam-point positive">"+"</span> }.into_any(),
        AnnotationTool::SamNegative => view! { <span class="sam-point negative">"−"</span> }.into_any(),
        AnnotationTool::SamBox => view! {
            <svg class="tool-icon outline" viewBox="0 0 20 20"><rect x="3" y="4" width="14" height="12" rx="1"/></svg>
        }.into_any(),
        AnnotationTool::SamPolygon => view! {
            <svg class="tool-icon" viewBox="0 0 20 20"><path d="M10 2.5 L17 7 L14.5 16 L5.5 16 L3 7 Z"/></svg>
        }.into_any(),
        AnnotationTool::SamBrushAdd => view! { <span class="tool-glyph">"✎+"</span> }.into_any(),
        AnnotationTool::SamBrushSubtract => view! { <span class="tool-glyph">"✎−"</span> }.into_any(),
        AnnotationTool::SamBrushErase => view! { <span class="tool-glyph">"⌫"</span> }.into_any(),
        AnnotationTool::SamCorrectionAdd => view! { <span class="tool-glyph">"●+"</span> }.into_any(),
        AnnotationTool::SamCorrectionRemove => view! { <span class="tool-glyph">"●−"</span> }.into_any(),
        AnnotationTool::SamCorrectionPick => view! { <span class="tool-glyph">"◉"</span> }.into_any(),
        AnnotationTool::LandmarkPlace => view! { <span class="tool-glyph">"✦+"</span> }.into_any(),
        AnnotationTool::LandmarkSelect => view! { <span class="tool-glyph">"✦"</span> }.into_any(),
        AnnotationTool::LandmarkRelocate => view! { <span class="tool-glyph">"✦→"</span> }.into_any(),
    }
}
