//! Botones extra del ratón sin implementación: un hook inerte y sin permiso.

/// Primer botón que se puede asignar (la rueda). Los anteriores son los principales.
pub const FIRST_EXTRA_BUTTON: i64 = 2;

/// Hook inerte: no captura nada ni llama nunca a `on_press`.
pub struct MouseButtonHook;

impl MouseButtonHook {
    pub fn start(_on_press: impl Fn(i64) + Send + 'static) -> Self {
        Self
    }

    pub fn set_buttons(&self, _buttons: impl IntoIterator<Item = i64>) {}

    pub fn set_learning(&self, _on: bool) {}
}

/// Sin implementación no hay permiso que conceder.
pub fn has_permission() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_is_inert() {
        let hook = MouseButtonHook::start(|_| panic!("no debe llamarse"));
        hook.set_buttons([2, 3]);
        hook.set_learning(true);
        assert!(!has_permission());
    }
}
