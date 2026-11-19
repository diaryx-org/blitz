use crate::{
    BaseDocument, ElementData, Node as BlitzDomNode, NodeData, NodeId as BlitzDomNodeId, local_name,
};
use accesskit::{
    Action, Node as AccessKitNode, NodeId, Orientation, Rect, Role, Toggled, TreeId, TreeInfo,
    TreeUpdate,
};
use style::properties::longhands::visibility;
use stylo_taffy::CopyStyleGetters;

impl BaseDocument {
    pub fn build_accessibility_tree(&self) -> TreeUpdate {
        let mut nodes = std::collections::HashMap::new();
        let mut window = AccessKitNode::new(Role::Window);
        let mut hidden_nodes = std::collections::HashSet::new();
        let mut labelled_by_nodes = Vec::new();
        let mut described_by_nodes = Vec::new();

        // While a modal dialog is open, what is behind it is inert, and out
        // of the tree, as a browser leaves it: only the dialog, and the
        // ancestors that hold it, remain.
        let modal = self.active_modal();
        let mut modal_path = std::collections::HashSet::new();
        let mut at = modal;
        while let Some(id) = at {
            modal_path.insert(id);
            at = self.nodes[id].parent;
        }
        let mut in_modal = std::collections::HashSet::new();

        self.visit(|node_id, node| {
            // Whitespace between elements is layout, not content.
            let blank_text = node.is_text_node() && node.text_content().trim().is_empty();
            let behind_modal = modal.is_some_and(|m| {
                if node_id == m || node.parent.is_some_and(|p| in_modal.contains(&p)) {
                    in_modal.insert(node_id);
                    false
                } else {
                    !modal_path.contains(&node_id)
                }
            });
            if blank_text
                || behind_modal
                || node.is_hidden_from_accessibility_tree()
                || node
                    .parent
                    .map(|p| hidden_nodes.contains(&p))
                    .unwrap_or(false)
            {
                hidden_nodes.insert(node_id);
                return;
            }
            let parent = node
                .parent
                .and_then(|parent_id| nodes.get_mut(&parent_id))
                .map(|(_, parent)| parent)
                .unwrap_or(&mut window);
            let (id, builder) = self.build_accessibility_node(node, parent);

            if node.attr(local_name!("aria-labelledby")).is_some() {
                labelled_by_nodes.push(node_id);
            }
            if node.attr(local_name!("aria-describedby")).is_some() {
                described_by_nodes.push(node_id);
            }
            nodes.insert(node_id, (id, builder));
        });

        let mut label = FlatText::default();
        for node_id in labelled_by_nodes {
            let Some(id_refs) = self.nodes[node_id].attr(local_name!("aria-labelledby")) else {
                continue;
            };
            let Some((id, mut builder)) = nodes.remove(&node_id) else {
                continue;
            };
            let mut has_target = false;
            label.clear();
            for target in self.referenced_dom_ids_to_node_ids(id_refs) {
                if !has_target {
                    builder.clear_labelled_by();
                    has_target = true;
                }
                if target == node_id || nodes.contains_key(&target) {
                    builder.push_labelled_by(NodeId(target.as_u64()));
                }
                self.nodes[target].write_text_alternative(&mut label);
                label.break_word();
            }
            if !label.text.is_empty() {
                builder.set_label(label.text.as_str());
            }
            nodes.insert(node_id, (id, builder));
        }

        for node_id in described_by_nodes {
            let Some(id_refs) = self.nodes[node_id].attr(local_name!("aria-describedby")) else {
                continue;
            };
            let Some((id, mut builder)) = nodes.remove(&node_id) else {
                continue;
            };
            for target in self.referenced_dom_ids_to_node_ids(id_refs) {
                if target == node_id || nodes.contains_key(&target) {
                    builder.push_described_by(NodeId(target.as_u64()));
                }
            }
            nodes.insert(node_id, (id, builder));
        }

        // Focus left on a node that is not in the tree (hidden, or behind a
        // modal) is the window's: AccessKit takes a focus it cannot find as
        // a broken tree.
        let focus = self
            .focus_node_id
            .filter(|id| nodes.contains_key(id))
            .map_or(u64::MAX, |id| id.as_u64());

        let mut nodes: Vec<_> = nodes
            .into_iter()
            .map(|(_, (id, node))| (id, node))
            .collect();
        nodes.push((NodeId(u64::MAX), window));

        let tree = TreeInfo::new(NodeId(u64::MAX));
        TreeUpdate {
            tree_id: TreeId::ROOT,
            nodes,
            tree: Some(tree),
            focus: NodeId(focus),
        }
    }

    /// The modal dialog on top, if one is open: the last shown element, in
    /// tree order, that is a `dialog` or `alertdialog` with
    /// `aria-modal="true"`. One inside a hidden subtree is not open.
    fn active_modal(&self) -> Option<BlitzDomNodeId> {
        let mut hidden = std::collections::HashSet::new();
        let mut modal = None;
        self.visit(|node_id, node| {
            if node.is_hidden_from_accessibility_tree()
                || node.parent.is_some_and(|p| hidden.contains(&p))
            {
                hidden.insert(node_id);
                return;
            }
            if let Some(element_data) = node.element_data()
                && element_data.attr(local_name!("aria-modal")) == Some("true")
                && matches!(
                    element_data.attr(local_name!("role")),
                    Some("dialog" | "alertdialog")
                )
            {
                modal = Some(node_id);
            }
        });
        modal
    }

    fn referenced_dom_ids_to_node_ids<'a>(
        &'a self,
        nodes_reference: &'a str,
    ) -> impl Iterator<Item = BlitzDomNodeId> + 'a {
        nodes_reference
            .split_ascii_whitespace()
            .filter_map(|dom_id| self.nodes_to_id.get(dom_id)?.first().copied())
    }

    fn build_accessibility_node(
        &self,
        node: &BlitzDomNode,
        parent: &mut AccessKitNode,
    ) -> (NodeId, AccessKitNode) {
        let id = NodeId(node.id.as_u64());

        let mut builder = AccessKitNode::default();
        if let Some(bounds) = self.accessibility_bounds(node) {
            builder.set_bounds(bounds);
        }
        if node.parent.is_none() {
            builder.set_role(Role::Window)
        } else if let Some(element_data) = node.element_data() {
            let name = element_data.name.local.to_string();
            let role_attr = element_data.attr(local_name!("role"));

            // TODO: The roles of elements with strong native semantics cannot be overridden; see
            // https://www.w3.org/TR/wai-aria-1.2/#host_general_conflict.
            let role = role_attr
                .and_then(role_from_name)
                .or_else(|| role_from_element_data(element_data))
                // An element with no semantics of its own (a `div`, a `span`)
                // is a generic container, which adapters pass through, as a
                // browser's tree does; `Unknown` is shown as an unnamed element.
                .unwrap_or(Role::GenericContainer);

            builder.set_role(role);

            // What a click would do, assistive tech may ask for: a press of a
            // button, a link, a menu item, a choice. The host carries it out.
            if takes_click(role) {
                builder.add_action(Action::Click);
            }

            // https://www.w3.org/TR/wai-aria-1.2/#tree_exclusion
            if element_data.attr(local_name!("aria-hidden")) == Some("true") {
                builder.set_hidden();
            }

            if let Some(aria_expanded) = element_data.attr(local_name!("aria-expanded"))
                && let Ok(aria_expanded) = aria_expanded.parse()
            {
                builder.set_expanded(aria_expanded);
            }

            if element_data.attr(local_name!("aria-disabled")) == Some("true")
                || element_data.attr(local_name!("disabled")).is_some()
            {
                builder.set_disabled();
            }

            write_aria_states(element_data, role, &mut builder);

            // A text field's text is its editor's, not the page's: no text
            // node holds it. It is the field's value, which assistive tech
            // may replace, and the field may be focused.
            if let Some(input) = element_data.text_input_data() {
                // A password input's editor holds only its bullets.
                let text = input.editor.raw_text();
                if input.is_password() {
                    builder.set_value("•".repeat(text.chars().count()));
                } else {
                    builder.set_value(text);
                }
                if let Some(placeholder) = element_data.attr(local_name!("placeholder")) {
                    builder.set_placeholder(placeholder);
                }
                if element_data.attr(local_name!("readonly")).is_some() {
                    builder.set_read_only();
                }
                if !builder.is_disabled() {
                    builder.add_action(Action::Focus);
                    if !builder.is_read_only() {
                        builder.add_action(Action::SetValue);
                    }
                }
            }

            if let Some(aria_selected) = element_data.attr(local_name!("aria-selected"))
                && let Ok(aria_selected) = aria_selected.parse()
            {
                builder.set_selected(aria_selected);
            }

            if let Some(aria_label) = element_data.attr(local_name!("aria-label")) {
                builder.set_label(aria_label);
            }
            if let Some(aria_description) = element_data.attr(local_name!("aria-description")) {
                builder.set_description(aria_description);
            }
            if let Some(aria_level) = element_data.attr(local_name!("aria-level"))
                && let Ok(aria_level) = aria_level.parse::<usize>()
                // Accesskit levels are 0-based, while ARIA levels are 1-based
                // See https://docs.rs/accesskit/latest/accesskit/struct.Node.html#method.level
                && let Some(aria_level) = aria_level.checked_sub(1)
            {
                builder.set_level(aria_level);
            } else if let Some(default_level) = default_level_for_tag(&name) {
                builder.set_level(default_level);
            } else if let Some(default_level) = default_level_for_role(role) {
                builder.set_level(default_level);
            }

            builder.set_html_tag(name);
        } else if node.is_text_node() {
            // A text run belongs to a text field's editing model, and every
            // adapter drops it from the tree outside one. The page's own text
            // is static text: a label, whose text is its value by AccessKit's
            // convention (which the iOS adapter follows strictly).
            if self.in_text_field(node) {
                builder.set_role(Role::TextRun);
                builder.set_value(node.text_content());
            } else {
                let mut text = FlatText::default();
                text.push(&node.text_content());
                builder.set_role(Role::Label);
                builder.set_value(text.text);
            }
            parent.push_labelled_by(id)
        }

        parent.push_child(id);

        (id, builder)
    }

    /// Whether a text node is inside an `input` or a `textarea`.
    fn in_text_field(&self, node: &BlitzDomNode) -> bool {
        let mut at = node.parent;
        while let Some(id) = at {
            let n = &self.nodes[id];
            if let Some(e) = n.element_data()
                && matches!(&*e.name.local, "input" | "textarea")
            {
                return true;
            }
            at = n.parent;
        }
        false
    }

    /// The node's bounding box in physical pixels relative to the viewport origin,
    /// which is the coordinate space AccessKit expects for `bounds`. Text nodes have
    /// no layout box of their own, so they use their parent element's bounds.
    fn accessibility_bounds(&self, node: &BlitzDomNode) -> Option<Rect> {
        // The document has no box of its own: it is the viewport. Without
        // bounds it is a 0×0 element, which some consumers (XCUITest) take
        // to hide everything under it.
        if node.parent.is_none() {
            let (width, height) = self.viewport().window_size;
            return Some(Rect::new(0.0, 0.0, width as f64, height as f64));
        }
        let node_id = if node.is_text_node() {
            node.parent?
        } else if node.is_element() || node.parent.is_none() {
            node.id
        } else {
            return None;
        };
        let rect = self.get_client_bounding_rect(node_id)?;
        let scale = self.viewport().scale_f64();
        Some(Rect::new(
            rect.x * scale,
            rect.y * scale,
            (rect.x + rect.width) * scale,
            (rect.y + rect.height) * scale,
        ))
    }
}

impl BlitzDomNode {
    // https://www.w3.org/TR/wai-aria-1.2/#tree_exclusion
    fn is_hidden_from_accessibility_tree(&self) -> bool {
        self.try_stylo_element_data()
            .as_ref()
            .and_then(|s| s.get())
            .and_then(|s| {
                let style = s.styles.get_primary()?;
                Some(
                    style.get_box().get_display().is_none()
                        || style.clone_visibility() != visibility::computed_value::T::Visible,
                )
            })
            .unwrap_or(false)
    }

    fn write_text_alternative(&self, out: &mut FlatText) {
        match self
            .attr(local_name!("aria-label"))
            .filter(|aria_label| !aria_label.trim_ascii().is_empty())
        {
            Some(aria_label) => out.push(aria_label),
            None => self.write_flat_text_content(out),
        }
    }

    fn write_flat_text_content(&self, out: &mut FlatText) {
        match &self.data {
            NodeData::Text(data) => out.push(&data.content),
            NodeData::Element(..) | NodeData::AnonymousBlock(..) => {
                for &child_id in &self.children {
                    self.with(child_id).write_flat_text_content(out);
                }
            }
            _ => {}
        }
    }
}

#[derive(Default)]
struct FlatText {
    text: String,
    pending_space: bool,
}

impl FlatText {
    fn push(&mut self, text: &str) {
        for (i, word) in text.split(|c: char| c.is_ascii_whitespace()).enumerate() {
            self.pending_space |= i > 0;
            if word.is_empty() {
                continue;
            }
            if self.pending_space && !self.text.is_empty() {
                self.text.push(' ');
            }
            self.pending_space = false;
            self.text.push_str(word);
        }
    }

    fn break_word(&mut self) {
        self.pending_space = true;
    }

    fn clear(&mut self) {
        self.text.clear();
        self.pending_space = false;
    }
}

/// An attribute by name, for the ARIA attributes markup5ever has no atom
/// for.
fn attr<'a>(element_data: &'a ElementData, name: &str) -> Option<&'a str> {
    element_data
        .attrs()
        .iter()
        .find(|a| &*a.name.local == name)
        .map(|a| &*a.value)
}

/// `true`, `false` or `mixed`, as ARIA's tristate attributes take them.
fn tristate(value: &str) -> Option<Toggled> {
    match value.trim() {
        "true" => Some(Toggled::True),
        "false" => Some(Toggled::False),
        "mixed" => Some(Toggled::Mixed),
        _ => None,
    }
}

/// The states ARIA gives a widget, as AccessKit's: whether it is ticked or
/// pressed, its value and range, whether a dialog is modal, which way a
/// group runs. And a native checkbox's or radio button's `checked`.
fn write_aria_states(element_data: &ElementData, role: Role, builder: &mut AccessKitNode) {
    // https://www.w3.org/TR/wai-aria-1.2/#aria-checked
    let checkable = matches!(
        role,
        Role::CheckBox
            | Role::Switch
            | Role::RadioButton
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::ListBoxOption
            | Role::TreeItem
    );
    let checked = attr(element_data, "aria-checked").and_then(tristate);
    if checkable && let Some(t) = checked {
        builder.set_toggled(t);
    } else if checkable
        && &*element_data.name.local == "input"
        && matches!(
            element_data.attr(local_name!("type")),
            Some("checkbox") | Some("radio")
        )
    {
        let on = element_data
            .checkbox_input_checked()
            .unwrap_or(element_data.attr(local_name!("checked")).is_some());
        builder.set_toggled(if on { Toggled::True } else { Toggled::False });
    }
    // https://www.w3.org/TR/wai-aria-1.2/#aria-pressed: a toggle button.
    if role == Role::Button
        && let Some(t) = attr(element_data, "aria-pressed").and_then(tristate)
    {
        builder.set_toggled(t);
    }

    // https://www.w3.org/TR/wai-aria-1.2/#aria-valuenow
    let number = |name| attr(element_data, name).and_then(|v| v.trim().parse::<f64>().ok());
    if let Some(v) = number("aria-valuenow") {
        builder.set_numeric_value(v);
    }
    if let Some(v) = number("aria-valuemin") {
        builder.set_min_numeric_value(v);
    }
    if let Some(v) = number("aria-valuemax") {
        builder.set_max_numeric_value(v);
    }
    if let Some(text) = attr(element_data, "aria-valuetext") {
        builder.set_value(text);
    }

    if attr(element_data, "aria-modal") == Some("true") {
        builder.set_modal();
    }
    match attr(element_data, "aria-orientation") {
        Some("horizontal") => builder.set_orientation(Orientation::Horizontal),
        Some("vertical") => builder.set_orientation(Orientation::Vertical),
        _ => {}
    }
}

/// Whether assistive tech may ask a node of `role` to be clicked.
fn takes_click(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::Link
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::CheckBox
            | Role::RadioButton
            | Role::Tab
            | Role::ListBoxOption
            | Role::Switch
    )
}

fn role_from_name(name: &str) -> Option<Role> {
    match name {
        "alert" => Some(Role::Alert),
        "alertdialog" => Some(Role::AlertDialog),
        "button" => Some(Role::Button),
        "checkbox" => Some(Role::CheckBox),
        "dialog" => Some(Role::Dialog),
        "gridcell" => Some(Role::GridCell),
        "link" => Some(Role::Link),
        "log" => Some(Role::Log),
        "marquee" => Some(Role::Marquee),
        "menuitem" => Some(Role::MenuItem),
        "menuitemcheckbox" => Some(Role::MenuItemCheckBox),
        "menuitemradio" => Some(Role::MenuItemRadio),
        "option" => Some(Role::ListBoxOption),
        "switch" => Some(Role::Switch),
        "separator" => Some(Role::Splitter),
        "searchbox" => Some(Role::SearchInput),
        "none" | "presentation" => Some(Role::GenericContainer),
        "progressbar" => Some(Role::ProgressIndicator),
        "radio" => Some(Role::RadioButton),
        "scrollbar" => Some(Role::ScrollBar),
        "slider" => Some(Role::Slider),
        "spinbutton" => Some(Role::SpinButton),
        "status" => Some(Role::Status),
        "tab" => Some(Role::Tab),
        "tabpanel" => Some(Role::TabPanel),
        "textbox" => Some(Role::TextInput),
        "timer" => Some(Role::Timer),
        "tooltip" => Some(Role::Tooltip),
        "treeitem" => Some(Role::TreeItem),
        "combobox" => Some(Role::ComboBox),
        "grid" => Some(Role::Grid),
        "listbox" => Some(Role::ListBox),
        "menu" => Some(Role::Menu),
        "menubar" => Some(Role::MenuBar),
        "radiogroup" => Some(Role::RadioGroup),
        "tablist" => Some(Role::TabList),
        "tree" => Some(Role::Tree),
        "treegrid" => Some(Role::TreeGrid),
        "article" => Some(Role::Article),
        "columnheader" => Some(Role::ColumnHeader),
        "definition" => Some(Role::Definition),
        "document" => Some(Role::Document),
        "group" => Some(Role::Group),
        "heading" => Some(Role::Heading),
        "img" => Some(Role::Image),
        "list" => Some(Role::List),
        "listitem" => Some(Role::ListItem),
        "math" => Some(Role::Math),
        "note" => Some(Role::Note),
        "region" => Some(Role::Region),
        "row" => Some(Role::Row),
        "rowgroup" => Some(Role::RowGroup),
        "rowheader" => Some(Role::RowHeader),
        "toolbar" => Some(Role::Toolbar),
        "application" => Some(Role::Application),
        "banner" => Some(Role::Banner),
        "complementary" => Some(Role::Complementary),
        "contentinfo" => Some(Role::ContentInfo),
        "form" => Some(Role::Form),
        "main" => Some(Role::Main),
        "navigation" => Some(Role::Navigation),
        "search" => Some(Role::Search),
        _ => None,
    }
}

fn default_level_for_tag(name: &str) -> Option<usize> {
    // Accesskit levels are 0-based, while ARIA levels are 1-based
    // See https://docs.rs/accesskit/latest/accesskit/struct.Node.html#method.level
    match name {
        "h1" => Some(0),
        "h2" => Some(1),
        "h3" => Some(2),
        "h4" => Some(3),
        "h5" => Some(4),
        "h6" => Some(5),
        _ => None,
    }
}

fn default_level_for_role(role: Role) -> Option<usize> {
    match role {
        // ARIA specifies an implicit level of 2 for the heading role. Accesskit levels are 0-based,
        // so this turns into level 1
        Role::Heading => Some(1),
        _ => None,
    }
}

fn role_from_element_data(element_data: &ElementData) -> Option<Role> {
    // <https://www.w3.org/TR/html-aam-1.0/>
    match &*element_data.name.local {
        // Document structure
        "article" => Some(Role::Article),
        "aside" => Some(Role::Complementary),
        "footer" => Some(Role::Footer),
        "header" => Some(Role::Header),
        "main" => Some(Role::Main),
        "nav" => Some(Role::Navigation),
        "search" => Some(Role::Search),
        "section" => Some(Role::Section),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Some(Role::Heading),
        "p" => Some(Role::Paragraph),
        "blockquote" => Some(Role::Blockquote),
        "figure" => Some(Role::Figure),
        "figcaption" | "caption" => Some(Role::Caption),
        "hr" => Some(Role::Splitter),

        // Grouping
        "ul" | "ol" | "menu" => Some(Role::List),
        "li" => Some(Role::ListItem),
        "dl" => Some(Role::DescriptionList),
        "dt" => Some(Role::Term),
        "dd" => Some(Role::Definition),
        "dialog" => Some(Role::Dialog),
        "fieldset" => Some(Role::Group),
        "form" => Some(Role::Form),
        "div" => Some(Role::GenericContainer),

        // Tables
        "table" => Some(Role::Table),
        "thead" | "tbody" | "tfoot" => Some(Role::RowGroup),
        "tr" => Some(Role::Row),
        "td" => Some(Role::Cell),
        "th" => match element_data.attr(local_name!("scope")) {
            Some("row") | Some("rowgroup") => Some(Role::RowHeader),
            _ => Some(Role::ColumnHeader),
        },

        // Interactive
        // An <a> is only a link when it has an href.
        "a" => match element_data.attr(local_name!("href")) {
            Some(_) => Some(Role::Link),
            None => Some(Role::GenericContainer),
        },
        "button" => Some(Role::Button),
        "label" => Some(Role::Label),
        "legend" => Some(Role::Label),
        "select" => match element_data.attr(local_name!("multiple")) {
            Some(_) => Some(Role::ListBox),
            None => Some(Role::ComboBox),
        },
        "option" => Some(Role::ListBoxOption),
        "switch" => Some(Role::Switch),
        "separator" => Some(Role::Splitter),
        "searchbox" => Some(Role::SearchInput),
        "none" | "presentation" => Some(Role::GenericContainer),
        "textarea" => Some(Role::MultilineTextInput),
        "progress" => Some(Role::ProgressIndicator),
        "meter" => Some(Role::Meter),
        "output" => Some(Role::Status),
        "summary" => Some(Role::DisclosureTriangle),

        // Inline semantics
        "code" => Some(Role::Code),
        "em" => Some(Role::Emphasis),
        "strong" => Some(Role::Strong),
        "mark" => Some(Role::Mark),
        "time" => Some(Role::Time),
        // An empty `alt` marks an image as decorative: it's presentational,
        // as `role="none"` is (https://www.w3.org/TR/html-aam-1.0/#el-img-empty-alt).
        "img" => match element_data.attr(local_name!("alt")) {
            Some("") => Some(Role::GenericContainer),
            _ => Some(Role::Image),
        },
        "iframe" => Some(Role::Iframe),

        "input" => {
            let ty = element_data.attr(local_name!("type")).unwrap_or("text");
            match ty {
                "button" | "submit" | "reset" => Some(Role::Button),
                "checkbox" => Some(Role::CheckBox),
                "color" => Some(Role::ColorWell),
                "date" => Some(Role::DateInput),
                "datetime-local" => Some(Role::DateTimeInput),
                "email" => Some(Role::EmailInput),
                "number" => Some(Role::NumberInput),
                "password" => Some(Role::PasswordInput),
                "radio" => Some(Role::RadioButton),
                "range" => Some(Role::Slider),
                "search" => Some(Role::SearchInput),
                "tel" => Some(Role::PhoneNumberInput),
                "time" => Some(Role::TimeInput),
                _ => Some(Role::TextInput),
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::{BaseDocument, DocumentConfig, qual_name};
    use accesskit::NodeId;
    use blitz_traits::shell::{ColorScheme, Viewport};

    #[test]
    fn nodes_have_layout_bounds() {
        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(800, 600, 2.0, ColorScheme::Light)),
            ..Default::default()
        });
        doc.add_user_agent_stylesheet(crate::document::UserAgentStylesheet::parse(
            "html, body, div { display: block; } body { margin: 0; } \
             div { margin-left: 10px; margin-top: 20px; width: 300px; height: 100px; }",
        ));
        let root_id = doc.root_node().id;

        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let body = mutator.create_element(qual_name!("body"), vec![]);
        let div = mutator.create_element(qual_name!("div"), vec![]);
        let text = mutator.create_text_node("some text");
        let button = mutator.create_element(qual_name!("button"), vec![]);
        mutator.append_children(div, &[text, button]);
        mutator.append_children(body, &[div]);
        mutator.append_children(html, &[body]);
        mutator.append_children(root_id, &[html]);
        drop(mutator);
        doc.resolve(0.0);

        let update = doc.build_accessibility_tree();
        let find = |id: crate::NodeId| {
            update
                .nodes
                .iter()
                .find(|(n, _)| *n == NodeId(id.as_u64()))
                .map(|(_, node)| node)
                .unwrap()
        };

        // Bounds are in physical pixels (scale factor 2.0).
        let div_bounds = find(div).bounds().unwrap();
        assert_eq!(div_bounds.x0, 20.0);
        assert_eq!(div_bounds.y0, 40.0);
        assert_eq!(div_bounds.width(), 600.0);
        assert_eq!(div_bounds.height(), 200.0);

        // Text nodes inherit their parent element's bounds.
        assert_eq!(find(text).bounds().unwrap(), div_bounds);

        // The document node takes the viewport's bounds.
        let document_bounds = find(root_id).bounds().unwrap();
        assert_eq!(
            (document_bounds.width(), document_bounds.height()),
            (800.0, 600.0)
        );

        // Page text is static text, its text the label's value.
        assert_eq!(find(text).role(), accesskit::Role::Label);
        assert_eq!(find(text).value(), Some("some text"));
        // A button may be clicked by assistive tech; a div may not.
        assert!(find(button).supports_action(accesskit::Action::Click));
        assert!(!find(div).supports_action(accesskit::Action::Click));
        // A `div` is a generic container, passed through.
        assert_eq!(find(div).role(), accesskit::Role::GenericContainer);

        let body_bounds = find(body).bounds().unwrap();
        assert_eq!(body_bounds.x0, 0.0);
        assert_eq!(body_bounds.width(), 800.0);
    }

    #[test]
    fn aria_states_are_accesskits() {
        use crate::Attribute;
        use accesskit::{Role, Toggled};

        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        let root_id = doc.root_node().id;
        let at = |pairs: &[(&str, &str)]| -> Vec<Attribute> {
            pairs
                .iter()
                .map(|(n, v)| Attribute {
                    name: crate::QualName::new(None, crate::ns!(), crate::LocalName::from(*n)),
                    value: v.to_string(),
                })
                .collect()
        };
        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let check = mutator.create_element(
            qual_name!("div"),
            at(&[("role", "checkbox"), ("aria-checked", "true")]),
        );
        let switch = mutator.create_element(
            qual_name!("div"),
            at(&[("role", "switch"), ("aria-checked", "false")]),
        );
        let toggle = mutator.create_element(qual_name!("button"), at(&[("aria-pressed", "mixed")]));
        let slider = mutator.create_element(
            qual_name!("div"),
            at(&[
                ("role", "slider"),
                ("aria-valuenow", "0.4"),
                ("aria-valuemin", "0"),
                ("aria-valuemax", "1"),
                ("aria-valuetext", "40%"),
                ("aria-orientation", "horizontal"),
            ]),
        );
        let off = mutator.create_element(qual_name!("button"), at(&[("disabled", "")]));
        let rule = mutator.create_element(qual_name!("div"), at(&[("role", "separator")]));
        mutator.append_children(html, &[check, switch, toggle, slider, off, rule]);
        mutator.append_children(root_id, &[html]);
        drop(mutator);
        doc.resolve(0.0);

        let update = doc.build_accessibility_tree();
        let find = |id: crate::NodeId| {
            update
                .nodes
                .iter()
                .find(|(n, _)| *n == NodeId(id.as_u64()))
                .map(|(_, node)| node)
                .unwrap()
        };
        assert_eq!(find(check).toggled(), Some(Toggled::True));
        assert_eq!(find(switch).role(), Role::Switch);
        assert_eq!(find(switch).toggled(), Some(Toggled::False));
        assert_eq!(find(toggle).toggled(), Some(Toggled::Mixed));
        let s = find(slider);
        assert_eq!(s.numeric_value(), Some(0.4));
        assert_eq!(s.min_numeric_value(), Some(0.0));
        assert_eq!(s.max_numeric_value(), Some(1.0));
        assert_eq!(s.value(), Some("40%"));
        assert_eq!(s.orientation(), Some(accesskit::Orientation::Horizontal));
        assert!(find(off).is_disabled());
        assert_eq!(find(rule).role(), Role::Splitter);
    }

    #[test]
    fn a_modal_dialog_hides_what_is_behind_it() {
        use crate::Attribute;

        let mut doc = BaseDocument::new(DocumentConfig {
            viewport: Some(Viewport::new(800, 600, 1.0, ColorScheme::Light)),
            ..Default::default()
        });
        doc.add_user_agent_stylesheet(crate::document::UserAgentStylesheet::parse(
            "html, body, div, button { display: block; } .gone { display: none; }",
        ));
        let root_id = doc.root_node().id;
        let at = |pairs: &[(&str, &str)]| -> Vec<Attribute> {
            pairs
                .iter()
                .map(|(n, v)| Attribute {
                    name: crate::QualName::new(None, crate::ns!(), crate::LocalName::from(*n)),
                    value: v.to_string(),
                })
                .collect()
        };
        let modal = [("role", "dialog"), ("aria-modal", "true")];
        let mut mutator = doc.mutate();
        let html = mutator.create_element(qual_name!("html"), vec![]);
        let body = mutator.create_element(qual_name!("body"), vec![]);
        let page = mutator.create_element(qual_name!("div"), vec![]);
        let behind = mutator.create_element(qual_name!("button"), vec![]);
        let behind_text = mutator.create_text_node("Behind");
        // A closed template, kept mounted but not shown: not the modal.
        let closed = mutator.create_element(
            qual_name!("div"),
            at(&[
                ("role", "dialog"),
                ("aria-modal", "true"),
                ("class", "gone"),
            ]),
        );
        let layer = mutator.create_element(qual_name!("div"), vec![]);
        let scrim = mutator.create_element(qual_name!("button"), vec![]);
        let sheet = mutator.create_element(qual_name!("div"), at(&modal));
        let inside = mutator.create_element(qual_name!("button"), vec![]);
        let inside_text = mutator.create_text_node("Inside");
        mutator.append_children(behind, &[behind_text]);
        mutator.append_children(page, &[behind]);
        mutator.append_children(inside, &[inside_text]);
        mutator.append_children(sheet, &[inside]);
        mutator.append_children(layer, &[scrim, sheet]);
        mutator.append_children(body, &[page, layer, closed]);
        mutator.append_children(html, &[body]);
        mutator.append_children(root_id, &[html]);
        drop(mutator);
        // Focus left behind the sheet.
        doc.focus_node_id = Some(behind);
        doc.resolve(0.0);

        let update = doc.build_accessibility_tree();
        let has = |id: crate::NodeId| update.nodes.iter().any(|(n, _)| *n == NodeId(id.as_u64()));
        // The sheet, what is in it, and what holds it stay.
        for id in [root_id, html, body, layer, sheet, inside, inside_text] {
            assert!(has(id), "{id:?} should be in the tree");
        }
        // The page behind and the scrim beside it go.
        for id in [page, behind, behind_text, scrim, closed] {
            assert!(!has(id), "{id:?} should not be in the tree");
        }
        let (_, sheet_node) = update
            .nodes
            .iter()
            .find(|(n, _)| *n == NodeId(sheet.as_u64()))
            .unwrap();
        assert!(sheet_node.is_modal());
        // A focus behind the sheet is the window's, not a missing node.
        assert_eq!(update.focus, NodeId(u64::MAX));

        // Without the sheet, the page is back.
        doc.mutate().remove_node(layer);
        doc.resolve(0.0);
        let update = doc.build_accessibility_tree();
        assert!(
            update
                .nodes
                .iter()
                .any(|(n, _)| *n == NodeId(behind.as_u64()))
        );
        assert_eq!(update.focus, NodeId(behind.as_u64()));
    }
}
