use leptos::ev::MouseEvent;
use leptos::prelude::*;

/// Absolute path of the stylesheet on the build host. Portals copy this file
/// into their assets and link it, because the portal CSP forbids inline `<style>`.
pub const STYLESHEET_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/styles/tokens.css");

/// The stylesheet contents, for build steps that write their own copy.
pub const STYLES: &str = include_str!("../styles/tokens.css");

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ButtonVariant {
    #[default]
    Default,
    Outline,
    Destructive,
}

impl ButtonVariant {
    fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Outline => "outline",
            Self::Destructive => "destructive",
        }
    }
}

#[component]
pub fn Button(
    #[prop(optional)] variant: ButtonVariant,
    #[prop(optional, into)] disabled: Signal<bool>,
    #[prop(optional, into)] loading: Signal<bool>,
    #[prop(optional)] submit: bool,
    #[prop(optional)] class: &'static str,
    #[prop(optional)] on_click: Option<Callback<MouseEvent>>,
    children: Children,
) -> impl IntoView {
    view! {
        <button
            type=if submit { "submit" } else { "button" }
            class=format!("eu-button {class}")
            data-variant=variant.as_str()
            disabled=move || disabled.get() || loading.get()
            aria-busy=move || loading.get().then_some("true")
            on:click=move |event| {
                if let Some(on_click) = on_click {
                    on_click.run(event);
                }
            }
        >
            {children()}
        </button>
    }
}

#[component]
pub fn TextField(
    #[prop(into)] id: String,
    #[prop(into)] label: TextProp,
    value: RwSignal<String>,
    #[prop(optional, default = "text")] kind: &'static str,
    #[prop(optional)] autocomplete: Option<&'static str>,
    #[prop(optional)] required: bool,
    #[prop(optional, into)] disabled: Signal<bool>,
    #[prop(optional, into)] error: Signal<Option<String>>,
) -> impl IntoView {
    let error_id = format!("{id}-error");
    view! {
        <div class="eu-field">
            <label for=id.clone()>{move || label.get()}</label>
            <input
                class="eu-input"
                id=id
                type=kind
                autocomplete=autocomplete
                required=required
                disabled=move || disabled.get()
                aria-invalid=move || error.with(Option::is_some).then_some("true")
                aria-describedby={
                    let error_id = error_id.clone();
                    move || error.with(Option::is_some).then(|| error_id.clone())
                }
                prop:value=move || value.get()
                on:input=move |event| value.set(event_target_value(&event))
            />
            {move || {
                error
                    .get()
                    .map(|message| {
                        view! {
                            <p class="eu-field-error" id=error_id.clone() role="alert">
                                {message}
                            </p>
                        }
                    })
            }}
        </div>
    }
}

/// A horizontally scrolling table. Children are body rows: `<tr>` holding `<td>`.
#[component]
pub fn Table(columns: Vec<&'static str>, children: Children) -> impl IntoView {
    view! {
        <div class="eu-table" tabindex="0">
            <table>
                <thead>
                    <tr>{columns.into_iter().map(|name| view! { <th scope="col">{name}</th> }).collect_view()}</tr>
                </thead>
                <tbody>{children()}</tbody>
            </table>
        </div>
    }
}

#[component]
pub fn Skeleton() -> impl IntoView {
    view! { <span class="eu-skeleton" aria-hidden="true"></span> }
}

#[component]
pub fn TableSkeleton(columns: usize, #[prop(optional, default = 5)] rows: usize) -> impl IntoView {
    view! {
        <div class="eu-table" role="status" aria-label="Loading">
            <table>
                <tbody>
                    {(0..rows)
                        .map(|_| {
                            view! {
                                <tr>
                                    {(0..columns)
                                        .map(|_| {
                                            view! {
                                                <td>
                                                    <Skeleton/>
                                                </td>
                                            }
                                        })
                                        .collect_view()}
                                </tr>
                            }
                        })
                        .collect_view()}
                </tbody>
            </table>
        </div>
    }
}

#[component]
pub fn ErrorState(#[prop(into)] message: TextProp, on_retry: Callback<()>) -> impl IntoView {
    view! {
        <div class="eu-error" role="alert">
            <p>{move || message.get()}</p>
            <Button variant=ButtonVariant::Outline on_click=Callback::new(move |_| on_retry.run(()))>
                "Retry load"
            </Button>
        </div>
    }
}

/// Sidebar that becomes a top-bar drawer below 768px.
#[component]
pub fn Sidebar(
    #[prop(optional, into)] collapsed: Signal<bool>,
    #[prop(optional)] header: Option<AnyView>,
    #[prop(optional)] footer: Option<AnyView>,
    children: Children,
) -> impl IntoView {
    let open = RwSignal::new(false);
    view! {
        <aside
            class="eu-sidebar"
            data-state=move || if collapsed.get() { "collapsed" } else { "expanded" }
            data-open=move || open.get().to_string()
            on:keydown=move |event| {
                if event.key() == "Escape" {
                    open.set(false);
                }
            }
        >
            <button
                type="button"
                class="eu-button eu-sidebar-toggle"
                data-variant="outline"
                aria-controls="eu-sidebar-content"
                aria-expanded=move || open.get().to_string()
                on:click=move |_| open.update(|open| *open = !*open)
            >
                {move || if open.get() { "Close menu" } else { "Open menu" }}
            </button>
            <div class="eu-sidebar-content" id="eu-sidebar-content" on:click=move |_| open.set(false)>
                {header}
                <nav aria-label="Main">
                    <ul>{children()}</ul>
                </nav>
                {footer}
            </div>
        </aside>
    }
}

#[component]
pub fn SidebarItem(
    #[prop(into)] label: String,
    #[prop(into)] href: String,
    #[prop(optional, into)] active: Signal<bool>,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    view! {
        <li>
            <a
                class="eu-sidebar-item"
                href=href
                title=label
                aria-current=move || active.get().then_some("page")
            >
                {label.clone()}
            </a>
            {children.map(|children| view! { <ul>{children()}</ul> })}
        </li>
    }
}

/// Modal confirmation. While mounted it holds focus; Escape and the dismiss button close it.
#[component]
pub fn ConfirmDialog(
    open: RwSignal<bool>,
    #[prop(into)] title: String,
    #[prop(into)] message: String,
    #[prop(into)] confirm_label: String,
    #[prop(into)] dismiss_label: String,
    #[prop(optional)] destructive: bool,
    on_confirm: Callback<()>,
) -> impl IntoView {
    let dialog = NodeRef::<leptos::html::Dialog>::new();
    Effect::new(move |_| {
        let shown = open.get();
        if let Some(dialog) = dialog.get() {
            if shown && !dialog.open() {
                let _ = dialog.show_modal();
            } else if !shown && dialog.open() {
                dialog.close();
            }
        }
    });
    let variant = if destructive {
        ButtonVariant::Destructive
    } else {
        ButtonVariant::Default
    };
    view! {
        <dialog
            class="eu-dialog"
            node_ref=dialog
            aria-label=title
            on:close=move |_| open.set(false)
        >
            <h2>{title.clone()}</h2>
            <p>{message}</p>
            <div class="eu-dialog-actions">
                <Button variant=ButtonVariant::Outline on_click=Callback::new(move |_| open.set(false))>
                    {dismiss_label}
                </Button>
                <Button
                    variant=variant
                    on_click=Callback::new(move |_| {
                        open.set(false);
                        on_confirm.run(());
                    })
                >
                    {confirm_label}
                </Button>
            </div>
        </dialog>
    }
}

/// Shows an amount exactly as the API sent it, with tabular figures.
#[component]
pub fn MoneyText(#[prop(into)] amount: String, #[prop(into)] currency: String) -> impl IntoView {
    view! { <span class="eu-money">{format_money(&amount, &currency)}</span> }
}

/// Groups the integer digits of a decimal string without converting it to a float.
pub fn format_money(amount: &str, currency: &str) -> String {
    let (sign, digits) = match amount.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", amount),
    };
    let (whole, fraction) = digits.split_at(digits.find('.').unwrap_or(digits.len()));
    let valid = !whole.is_empty()
        && whole.bytes().all(|b| b.is_ascii_digit())
        && (fraction.is_empty()
            || (fraction.len() > 1 && fraction[1..].bytes().all(|b| b.is_ascii_digit())));
    if !valid {
        return format!("{currency} {amount}");
    }
    let mut grouped = String::with_capacity(amount.len() + whole.len() / 3);
    grouped.push_str(sign);
    for (i, ch) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    grouped.push_str(fraction);
    format!("{currency} {grouped}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stylesheet_is_linked_as_a_file_with_the_spacing_scale() {
        assert_eq!(std::fs::read_to_string(STYLESHEET_PATH).unwrap(), STYLES);
        for (i, px) in [4, 8, 16, 24, 32, 48, 64].into_iter().enumerate() {
            assert!(STYLES.contains(&format!("--eu-space-{}: {px}px;", i + 1)));
        }
    }

    #[test]
    fn money_keeps_every_digit() {
        assert_eq!(format_money("1234567.50", "USD"), "USD 1,234,567.50");
        assert_eq!(format_money("-1000", "EUR"), "EUR -1,000");
        assert_eq!(format_money("0.10", "USD"), "USD 0.10");
        assert_eq!(
            format_money("99999999999999999.99", "USD"),
            "USD 99,999,999,999,999,999.99"
        );
        assert_eq!(format_money("n/a", "USD"), "USD n/a");
    }
}
