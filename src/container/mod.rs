use arc_swap::ArcSwap;
use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, OnceLock};

/// Dynamic factory closure type for resolving bindings.
type BindingFactory = Arc<dyn Fn(&Container) -> Arc<dyn Any + Send + Sync> + Send + Sync>;

/// Callback executed before an item is resolved.
type BeforeResolvingCallback = Arc<dyn Fn(&Container) + Send + Sync>;

/// Callback executed after an item is resolved.
type AfterResolvingCallback = Arc<dyn Fn(&Arc<dyn Any + Send + Sync>, &Container) + Send + Sync>;

thread_local! {
    /// Active `(container_ptr, TypeId)` resolution stack on the current thread to detect
    /// circular dependencies before a `OnceLock` deadlock or factory stack overflow occurs.
    static ACTIVE_RESOLUTIONS: RefCell<Vec<(usize, TypeId)>> = const { RefCell::new(Vec::new()) };
}

struct ResolutionGuard {
    key: (usize, TypeId),
}

impl Drop for ResolutionGuard {
    fn drop(&mut self) {
        ACTIVE_RESOLUTIONS.with(|stack| {
            let mut stack = stack.borrow_mut();
            if let Some(pos) = stack.iter().rposition(|k| *k == self.key) {
                stack.remove(pos);
            }
        });
    }
}

#[derive(Clone)]
enum ServiceBinding {
    /// Instance binding: pre-constructed instance wrapped in Arc and stored directly into the container.
    Instance(Arc<dyn Any + Send + Sync>),
    /// Lazy singleton binding: instantiated once on the first request and cached for subsequent requests.
    Singleton {
        factory: BindingFactory,
        instance: Arc<OnceLock<Arc<dyn Any + Send + Sync>>>,
    },
    /// Transient factory binding: invoked every time `make::<T>()` is called.
    Factory(BindingFactory),
}

#[derive(Default)]
struct ContainerInner {
    /// Immutable, lock-free lookup table swapping atomic pointers for request-time reads.
    bindings: ArcSwap<HashMap<TypeId, ServiceBinding>>,
    /// Named string aliases for abstract types (e.g., "db" -> TypeId of DatabaseManager).
    aliases: ArcSwap<HashMap<String, TypeId>>,
    /// Callbacks invoked before resolving a type.
    before_resolving: ArcSwap<HashMap<TypeId, Vec<BeforeResolvingCallback>>>,
    /// Callbacks invoked after resolving a type.
    after_resolving: ArcSwap<HashMap<TypeId, Vec<AfterResolvingCallback>>>,
}

/// The core Container struct managing IoC resolution in `ruvel`.
///
/// Cloning a `Container` produces a cheap handle referencing the same underlying
/// bindings, aliases, and callbacks.
#[derive(Clone, Default)]
pub struct Container {
    inner: Arc<ContainerInner>,
}

fn update_map<K, V, F>(swap: &ArcSwap<HashMap<K, V>>, f: F)
where
    K: Clone + Eq + Hash,
    V: Clone,
    F: Fn(&mut HashMap<K, V>),
{
    swap.rcu(|current| {
        let mut next = (**current).clone();
        f(&mut next);
        Arc::new(next)
    });
}

impl Container {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a callback to be run before an item of type `T` is resolved.
    pub fn before_resolving<T: 'static, F>(&self, callback: F)
    where
        F: Fn(&Container) + Send + Sync + 'static,
    {
        let cb: BeforeResolvingCallback = Arc::new(callback);
        let type_id = TypeId::of::<T>();
        update_map(&self.inner.before_resolving, |map| {
            map.entry(type_id).or_default().push(Arc::clone(&cb));
        });
    }

    /// Register a callback to be run after an item of type `T` is resolved.
    pub fn after_resolving<T: Send + Sync + 'static, F>(&self, callback: F)
    where
        F: Fn(&Arc<T>, &Container) + Send + Sync + 'static,
    {
        let callback_wrapper: AfterResolvingCallback = Arc::new(move |any_arc, container| {
            if let Ok(downcasted) = any_arc.clone().downcast::<T>() {
                callback(&downcasted, container);
            }
        });
        let type_id = TypeId::of::<T>();
        update_map(&self.inner.after_resolving, |map| {
            map.entry(type_id)
                .or_default()
                .push(Arc::clone(&callback_wrapper));
        });
    }

    /// Bind a transient factory (equivalent to Laravel's `$container->bind()`).
    /// Invoked every time `make::<T>()` is resolved.
    pub fn bind<T, F>(&self, factory: F)
    where
        T: Send + Sync + 'static,
        F: Fn(&Container) -> T + Send + Sync + 'static,
    {
        let factory_fn: BindingFactory = Arc::new(move |c| Arc::new(factory(c)));
        let type_id = TypeId::of::<T>();
        update_map(&self.inner.bindings, |map| {
            map.insert(type_id, ServiceBinding::Factory(Arc::clone(&factory_fn)));
        });
    }

    /// Bind a lazy singleton (equivalent to Laravel's `$container->singleton()`).
    /// Instantiated once on the first resolution and reused across subsequent requests.
    pub fn singleton<T, F>(&self, factory: F)
    where
        T: Send + Sync + 'static,
        F: Fn(&Container) -> T + Send + Sync + 'static,
    {
        let binding = ServiceBinding::Singleton {
            factory: Arc::new(move |c| Arc::new(factory(c))),
            instance: Arc::new(OnceLock::new()),
        };
        let type_id = TypeId::of::<T>();
        update_map(&self.inner.bindings, |map| {
            map.insert(type_id, binding.clone());
        });
    }

    /// Save an existing instance into the container (equivalent to Laravel's `$container->instance()`).
    /// Automatically wraps the instance in `Arc::new(...)` before storing.
    pub fn instance<T>(&self, instance: T)
    where
        T: Send + Sync + 'static,
    {
        self.instance_arc(Arc::new(instance));
    }

    /// Save an existing `Arc<T>` into the container without re-wrapping or cloning `T`.
    pub fn instance_arc<T>(&self, instance: Arc<T>)
    where
        T: Send + Sync + 'static,
    {
        let erased: Arc<dyn Any + Send + Sync> = instance;
        let type_id = TypeId::of::<T>();
        update_map(&self.inner.bindings, |map| {
            map.insert(type_id, ServiceBinding::Instance(Arc::clone(&erased)));
        });
    }

    /// Register a string alias for a concrete type (e.g., `$container->alias('db', Database::class)`).
    pub fn alias<T: 'static>(&self, alias_name: &str) {
        let type_id = TypeId::of::<T>();
        update_map(&self.inner.aliases, |map| {
            map.insert(alias_name.to_string(), type_id);
        });
    }

    /// Resolve an instance of type T (equivalent to Laravel's `$container->make()`).
    pub fn make<T: Send + Sync + 'static>(&self) -> Result<Arc<T>, String> {
        self.resolve_by_type_id::<T>(TypeId::of::<T>())
    }

    /// Resolve an instance using a string alias.
    pub fn make_alias<T: Send + Sync + 'static>(&self, alias_name: &str) -> Result<Arc<T>, String> {
        let type_id = self
            .inner
            .aliases
            .load()
            .get(alias_name)
            .copied()
            .ok_or_else(|| format!("Alias '{}' not found in container", alias_name))?;

        if type_id != TypeId::of::<T>() {
            return Err(format!(
                "Alias '{}' does not match requested target type: {}",
                alias_name,
                std::any::type_name::<T>()
            ));
        }

        self.resolve_by_type_id::<T>(type_id)
    }

    fn resolve_by_type_id<T: Send + Sync + 'static>(
        &self,
        type_id: TypeId,
    ) -> Result<Arc<T>, String> {
        // Guard against circular resolution on this container + type (prevents OnceLock
        // deadlocks and transient factory stack overflows).
        let key = (Arc::as_ptr(&self.inner) as usize, type_id);
        let cycle = ACTIVE_RESOLUTIONS.with(|stack| {
            let mut stack = stack.borrow_mut();
            if stack.contains(&key) {
                true
            } else {
                stack.push(key);
                false
            }
        });
        if cycle {
            return Err(format!(
                "Circular dependency detected while resolving {}",
                std::any::type_name::<T>()
            ));
        }
        let _resolution_guard = ResolutionGuard { key };

        // 1. Snapshot and drop ArcSwap guard before running before_resolving callbacks.
        let before_callbacks = self.inner.before_resolving.load().get(&type_id).cloned();
        if let Some(callbacks) = before_callbacks {
            for callback in &callbacks {
                callback(self);
            }
        }

        // 2. Snapshot binding and drop ArcSwap guard before invoking user factories.
        let binding = self.inner.bindings.load().get(&type_id).cloned();
        let raw_instance: Arc<dyn Any + Send + Sync> = match binding {
            Some(ServiceBinding::Instance(instance)) => instance,
            Some(ServiceBinding::Singleton { factory, instance }) => {
                Arc::clone(instance.get_or_init(|| factory(self)))
            }
            Some(ServiceBinding::Factory(factory)) => factory(self),
            None => {
                return Err(format!(
                    "Unbound dependency requested: {:?}",
                    std::any::type_name::<T>()
                ));
            }
        };

        // 3. Snapshot and drop ArcSwap guard before running after_resolving callbacks.
        let after_callbacks = self.inner.after_resolving.load().get(&type_id).cloned();
        if let Some(callbacks) = after_callbacks {
            for callback in &callbacks {
                callback(&raw_instance, self);
            }
        }

        // 4. Downcast and return typed Arc<T>.
        raw_instance.downcast::<T>().map_err(|_| {
            format!(
                "Failed to downcast dependency to target type: {}",
                std::any::type_name::<T>()
            )
        })
    }
}
