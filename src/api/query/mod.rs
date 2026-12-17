//! Client filters, ordering, and direct relationships on a scoped model query.

mod parameters;

use std::fmt;

use crate::db::{Builder, Condition, Order};
use crate::model::Model;
use crate::pagination::{CursorPaginator, Paginator, SimplePaginator};
use crate::validation::InputValue;

/// A model's public fields and the queries its resource accepts.
///
/// `#[laravel::resource(model = Project)]` implements this trait and `From<Project>`.
/// Converting a model with `From` omits every `#[include]` field, even if the model has
/// already loaded the relationship. Only [`ApiQuery`] and [`ApiIncludes`] request those fields.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a model resource",
    note = "declare the resource with `#[laravel::resource(model = Model)]`"
)]
pub trait Resource: From<Self::Model> + 'static {
    /// The model the resource represents.
    type Model: Model;

    /// The public names of fields that accept equality filters.
    const FILTERS: &'static [&'static str];
    /// The public names of fields that accept ascending or descending order.
    const SORTS: &'static [&'static str];
    /// The public names of relationships a client may request.
    const INCLUDES: &'static [&'static str];

    #[doc(hidden)]
    const __RELATIONS: &'static [&'static Include<Self>];
    #[doc(hidden)]
    fn __filter(name: &str, value: InputValue) -> Option<Condition>;
    #[doc(hidden)]
    fn __sort(name: &str, descending: bool) -> Option<Order>;
    #[doc(hidden)]
    fn __project(model: Self::Model, requested: impl Fn(&str) -> bool) -> Self;
}

/// A relationship declared by `#[include]`, such as `ProjectResource::invoices`.
pub struct Include<R: Resource> {
    pub(super) name: &'static str,
    load: Load<R::Model>,
    exceeded_limit: fn(&R::Model) -> Option<u32>,
}

type Load<M> = fn(Builder<M>, Option<Condition>) -> Builder<M>;

impl<R: Resource> Include<R> {
    #[doc(hidden)]
    pub const fn __new(name: &'static str, load: Load<R::Model>, exceeded_limit: fn(&R::Model) -> Option<u32>) -> Self {
        Self {
            name,
            load,
            exceeded_limit,
        }
    }

    /// The public name of this relationship in `include=...` query parameters.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }
}

impl<R: Resource> fmt::Debug for Include<R> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name)
    }
}

/// The filters, sort, and relationships a client requested for a model resource.
///
/// For example, `?filter[active]=true&sort=-name&include=posts` requests active users
/// by descending name, with each user's posts. Use `#[filterable]`, `#[sortable]`, and
/// `#[include]` on the resource fields to accept these parameters. Names follow Serde's
/// output names. An unknown name, nested path, duplicate parameter, or invalid value
/// returns `400 Bad Request` before the handler runs.
///
/// ```no_run
/// use laravel::model::{HasMany, model};
/// use laravel::pagination::Paginator;
/// use laravel::prelude::*;
///
/// #[model]
/// pub struct User {
///     pub id: i64,
///     pub name: String,
///     pub active: bool,
///     #[has_many]
///     pub posts: HasMany<Post>,
/// }
///
/// #[model]
/// pub struct Post {
///     pub id: i64,
///     pub user_id: i64,
///     pub title: String,
///     pub published: bool,
/// }
///
/// #[laravel::resource(model = Post)]
/// struct PostResource {
///     title: String,
/// }
///
/// #[laravel::resource(model = User)]
/// struct UserResource {
///     #[sortable]
///     name: String,
///     #[filterable]
///     active: bool,
///     #[include(limit = 10)]
///     posts: Vec<PostResource>,
/// }
///
/// async fn index(query: ApiQuery<UserResource>) -> laravel::Result<Json<Paginator<UserResource>>> {
///     let query = query.constrain(UserResource::posts, Post::published.eq(true));
///     let users = User::query().apply(query).paginate(25).await?;
///
///     Ok(Json(users))
/// }
/// ```
///
/// An `#[include]` field gains an outer `Option` that Serde omits when the client leaves
/// the relationship out. Declare an optional relationship as `Option<OwnerResource>`:
/// a requested relationship without an owner serializes as `null`. A requested collection
/// with no matches serializes as `[]`.
///
/// A collection may contain up to 100 rows per parent by default. Set `#[include(limit = 10)]`
/// to change that limit. Laravel uses the database's `row_number()` window function to bound
/// each eager load. If any parent exceeds the limit, the whole query returns `400 Bad Request`.
#[derive(Debug)]
pub struct ApiQuery<R: Resource> {
    filters: Vec<Condition>,
    sort: Option<Order>,
    includes: Vec<Requested<R>>,
}

#[derive(Debug)]
struct Requested<R: Resource> {
    relation: &'static Include<R>,
    condition: Option<Condition>,
}

impl<R: Resource> ApiQuery<R> {
    /// Whether the client requested this relationship. Check permissions here before
    /// applying the query. `#[include]` does not authorize the request.
    #[must_use]
    pub fn includes(&self, relation: &Include<R>) -> bool {
        has_include(&self.includes, relation)
    }

    /// Restrict a requested relationship to rows matching `condition`. Each call adds to
    /// the relationship's filters. An unrequested relationship stays unloaded.
    #[must_use]
    pub fn constrain(mut self, relation: &Include<R>, condition: Condition) -> Self {
        constrain_include(&mut self.includes, relation, condition);
        self
    }
}

/// The relationships a client requested on a single-record endpoint.
///
/// Use `ApiIncludes` on `show`-style endpoints that take a bound model and only accept
/// `?include=...`. It rejects unknown parameters such as `filter` or `sort` with
/// `400 Bad Request`, documents only the `include` parameter in OpenAPI, and loads the
/// requested relationships onto the model when you call [`load`](Self::load).
///
/// ```no_run
/// use laravel::model::{HasMany, model};
/// use laravel::prelude::*;
///
/// #[model]
/// pub struct Project {
///     pub id: i64,
///     pub name: String,
///     #[has_many]
///     pub invoices: HasMany<Invoice>,
/// }
///
/// #[model]
/// pub struct Invoice {
///     pub id: i64,
///     pub project_id: i64,
///     pub total_cents: i64,
/// }
///
/// #[laravel::resource(model = Invoice)]
/// struct InvoiceResource {
///     id: i64,
///     total_cents: i64,
/// }
///
/// #[laravel::resource(model = Project)]
/// struct ProjectResource {
///     id: i64,
///     name: String,
///     #[include]
///     invoices: Vec<InvoiceResource>,
/// }
///
/// #[laravel::endpoint]
/// async fn show(project: Project, query: ApiIncludes<ProjectResource>) -> laravel::Result<Json<ProjectResource>> {
///     Ok(Json(query.load(project).await?))
/// }
/// ```
#[derive(Debug)]
pub struct ApiIncludes<R: Resource> {
    includes: Vec<Requested<R>>,
}

impl<R: Resource> ApiIncludes<R> {
    /// Whether the client requested this relationship. Check permissions here before
    /// calling [`load`](Self::load). `#[include]` does not authorize the request.
    #[must_use]
    pub fn includes(&self, relation: &Include<R>) -> bool {
        has_include(&self.includes, relation)
    }

    /// Restrict a requested relationship to rows matching `condition`. Each call adds to
    /// the relationship's filters. An unrequested relationship stays unloaded.
    #[must_use]
    pub fn constrain(mut self, relation: &Include<R>, condition: Condition) -> Self {
        constrain_include(&mut self.includes, relation, condition);
        self
    }

    /// Load the requested relationships onto `model` and project it into `R`.
    ///
    /// Runs no queries when the client didn't request any relationships.
    ///
    /// # Errors
    ///
    /// Returns an error if loading a relationship fails or a requested collection exceeds its limit.
    #[track_caller]
    pub fn load(self, mut model: R::Model) -> impl Future<Output = crate::Result<R>> + Send {
        let mut loader = crate::model::__query::<R::Model>();
        let mut includes = Vec::with_capacity(self.includes.len());
        for item in self.includes {
            loader = (item.relation.load)(loader, item.condition);
            includes.push(item.relation);
        }
        async move {
            if !includes.is_empty() {
                laravel_database::model::__load_query(std::slice::from_mut(&mut model), loader).await?;
                check_limits(&includes, std::slice::from_ref(&model))?;
            }
            Ok(project(&includes, model))
        }
    }
}

fn has_include<R: Resource>(includes: &[Requested<R>], relation: &Include<R>) -> bool {
    includes.iter().any(|item| item.relation.name == relation.name)
}

fn constrain_include<R: Resource>(includes: &mut [Requested<R>], relation: &Include<R>, condition: Condition) {
    if let Some(item) = includes.iter_mut().find(|item| item.relation.name == relation.name) {
        item.condition = Some(match item.condition.take() {
            Some(existing) => existing & condition,
            None => condition,
        });
    }
}

/// Applies an [`ApiQuery`] to a model query. The [prelude](crate::prelude) imports this trait.
pub trait ApplyQuery<M: Model> {
    /// Add the client's filters to the query's existing restrictions. A requested sort
    /// replaces the query's ordering. The model's key breaks ties.
    fn apply<R: Resource<Model = M>>(self, query: ApiQuery<R>) -> ResourceQuery<R>;
}

impl<M: Model> ApplyQuery<M> for Builder<M> {
    fn apply<R: Resource<Model = M>>(mut self, query: ApiQuery<R>) -> ResourceQuery<R> {
        for filter in query.filters {
            self = self.filter(filter);
        }
        if let Some(sort) = query.sort {
            self = self.unordered().order_by(sort);
        }

        let mut includes = Vec::with_capacity(query.includes.len());
        for item in query.includes {
            self = (item.relation.load)(self, item.condition);
            includes.push(item.relation);
        }

        ResourceQuery {
            builder: self.order_by(M::META.key),
            includes,
        }
    }
}

/// A scoped model query that returns resources with only the requested relationships.
#[must_use = "a query does nothing until it runs"]
#[derive(Debug)]
pub struct ResourceQuery<R: Resource> {
    builder: Builder<R::Model>,
    includes: Vec<&'static Include<R>>,
}

impl<R: Resource> ResourceQuery<R> {
    /// Fetch every matching resource, loading each requested relationship in batches.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a requested collection exceeds its limit.
    #[track_caller]
    pub fn get(self) -> impl Future<Output = crate::Result<Vec<R>>> + Send {
        let rows = self.builder.get();
        async move {
            let models = rows.await?;
            check_limits(&self.includes, &models)?;
            Ok(models.into_iter().map(|model| project(&self.includes, model)).collect())
        }
    }

    /// Fetch the first matching resource, or `None` when no row matches.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a requested collection exceeds its limit.
    #[track_caller]
    pub fn first(self) -> impl Future<Output = crate::Result<Option<R>>> + Send {
        let row = self.builder.first();
        async move {
            let Some(model) = row.await? else {
                return Ok(None);
            };
            check_limits(&self.includes, std::slice::from_ref(&model))?;
            Ok(Some(project(&self.includes, model)))
        }
    }

    /// Fetch the first matching resource, or fail with `404 Not Found` when no row matches.
    ///
    /// # Errors
    ///
    /// Returns an error if no row matches, the query fails, or a requested collection exceeds its limit.
    #[track_caller]
    pub fn first_or_fail(self) -> impl Future<Output = crate::Result<R>> + Send {
        let row = self.builder.first_or_fail();
        async move {
            let model = row.await?;
            check_limits(&self.includes, std::slice::from_ref(&model))?;
            Ok(project(&self.includes, model))
        }
    }

    /// Count the matching models and fetch one page, keeping the query string in the page links.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a requested collection on this page exceeds its limit.
    #[track_caller]
    pub fn paginate(self, per_page: u64) -> impl Future<Output = crate::Result<Paginator<R>>> + Send {
        let page = self.builder.paginate(per_page);
        async move {
            let page = page.await?;
            check_limits(&self.includes, page.items())?;
            Ok(page.with_query_string().map(|model| project(&self.includes, model)))
        }
    }

    /// Fetch one page without counting total rows, keeping the query string in the page links.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a requested collection on this page exceeds its limit.
    #[track_caller]
    pub fn simple_paginate(self, per_page: u64) -> impl Future<Output = crate::Result<SimplePaginator<R>>> + Send {
        let page = self.builder.simple_paginate(per_page);
        async move {
            let page = page.await?;
            check_limits(&self.includes, page.items())?;
            Ok(page.with_query_string().map(|model| project(&self.includes, model)))
        }
    }

    /// Fetch one cursor-paginated page, keeping the query string in the page links.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a requested collection on this page exceeds its limit.
    #[track_caller]
    pub fn cursor_paginate(self, per_page: u64) -> impl Future<Output = crate::Result<CursorPaginator<R>>> + Send {
        let page = self.builder.cursor_paginate(per_page);
        async move {
            let page = page.await?;
            check_limits(&self.includes, page.items())?;
            Ok(page.with_query_string().map(|model| project(&self.includes, model)))
        }
    }
}

fn check_limits<R: Resource>(includes: &[&'static Include<R>], models: &[R::Model]) -> crate::Result<()> {
    for relation in includes {
        if let Some(limit) = models.iter().find_map(relation.exceeded_limit) {
            let message = format!(
                "The `{}` relationship exceeds its per-record limit of {limit}.",
                relation.name
            );
            return Err(crate::abort_with(400, message));
        }
    }

    Ok(())
}

fn project<R: Resource>(includes: &[&'static Include<R>], model: R::Model) -> R {
    R::__project(model, |name| includes.iter().any(|item| item.name == name))
}
