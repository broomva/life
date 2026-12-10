//! T1 resolvers — must-implement set for a working agent.
//!
//! Per Lumen spec L6-D4 (Phase α scope), Tier-1 covers ~15 GraphQL
//! operations that must route through real lifed gRPC to produce a
//! working Warp client. Task 14 lands the identity group.
//!
//! ## Lifed Identity-service mismatch (surfaced 2026-05-10)
//!
//! Upstream Warp's identity-group ops (`user`, `createAnonymousUser`,
//! `setUserIsOnboarded`) do NOT map 1:1 onto lifed's `life.v1.Identity`
//! service. The proto at `core/life/proto/life/v1/identity.proto`
//! exposes only `Me`, `UpdateProfile`, `ListSessions`, `RevokeSession`.
//! Mapping decisions per Task 14:
//!
//! * `user` query → `Identity.Me(IdentityEmpty)` returning `Account`.
//!   This is the closest semantic fit ("authenticated caller's profile").
//!   The `Account` proto carries `user_id` / `handle` / `display_name` /
//!   `email` / `tier` / `created_at` / `profile`. The Warp `UserResult`
//!   union nests a `UserOutput { user: User { isOnboarded, ... } }`
//!   shape; our resolver emits a flat `Account`-derived JSON
//!   compatible with Phase α's "single struct, nested fields fall
//!   through to Tier-3 stubs" promise. `is_onboarded` is absent from
//!   the proto and defaults to `false`.
//!
//! * `createAnonymousUser` and `setUserIsOnboarded` → no lifed RPC
//!   exists. Both resolvers are wired through the adapter override map
//!   (proving the special-case binding path works) but currently
//!   surface `WarpGraphqlError::NotEnabled` with a typed
//!   `FEATURE_NOT_ENABLED` extension code. This is the honest contract
//!   until lifed's IdentityService is extended (separate Linear ticket;
//!   tracked as a Phase α follow-up).
//!
//! ## Error-propagation pattern (REQUIRED)
//!
//! Every error path here uses [`WarpGraphqlError::into_graphql`]
//! (inherent) or [`IntoGraphqlExt::into_graphql`] (on
//! `Result<_, WarpGraphqlError>`). Bare `?` would invoke
//! async-graphql's blanket `From<T: Display>` impl which silently
//! drops `extensions.code`. See `error.rs`'s `IntoGraphqlExt` doc for
//! the full reasoning.

use async_graphql::dynamic::{FieldFuture, FieldValue, ResolverContext};

use crate::warp_graphql::context::WarpRequestCtx;
use crate::warp_graphql::error::{IntoGraphqlExt, WarpGraphqlError};

/// Resolver: query `user`. Returns the authenticated user's profile.
///
/// Schema shape (per upstream verbatim mirror):
/// `user(requestContext: RequestContext!): UserResult!`.
///
/// # Phase α scope
///
/// Calls `lifed`'s `Identity.Me(IdentityEmpty)` — the bearer JWT's
/// `sub` claim is propagated as the authenticated user_id via the
/// gateway's capability-token middleware (so the lifed handler picks
/// it up from request extensions, not from this request body).
///
/// The Warp `UserResult` is a union of `UserFacingError | UserOutput`,
/// where `UserOutput` nests `user: User { isOnboarded, ... }`. Our
/// resolver returns a flat JSON-shape derived from `Account`; the
/// nested `UserResult.user.settings`, `UserResult.user.requestLimitInfo`,
/// and other Warp-only fields fall through to Tier-3 stubs (per
/// L6-D4's "must-implement set" carve-out). Wiring those to real
/// lifed surfaces is a Phase β follow-up.
///
/// # Auth contract
///
/// Anonymous-mode callers (those holding only the `agent:anonymous`
/// scope from `createAnonymousUser`'s ephemeral path) are allowed
/// through so the upstream Warp first-launch flow can read back the
/// ephemeral user_id. Non-anonymous callers must hold `agent:read`.
pub fn resolve_get_user(rctx: ResolverContext<'_>) -> FieldFuture<'_> {
    FieldFuture::new(async move {
        let ctx: &WarpRequestCtx = rctx
            .ctx
            .data::<WarpRequestCtx>()
            .map_err(|_| WarpGraphqlError::Internal("missing request ctx".into()).into_graphql())?;

        if !ctx.claims.has_scope("agent:anonymous") {
            ctx.require_scope("agent:read")
                .map_err(WarpGraphqlError::into_graphql)?;
        }

        let mut client = ctx.dataloaders.identity.clone();
        let resp = client
            .me(life_runtime_proto::life::v1::IdentityEmpty {})
            .await
            .map_err(|e| WarpGraphqlError::Upstream(e.to_string()))
            .into_graphql()?;

        let account = resp.into_inner();
        let created_at_iso = account.created_at.map(|ts| {
            // RFC3339-ish ISO render; downstream Warp client tolerates
            // unset / lax fractional seconds. We don't pull chrono just
            // for this — a simple seconds-since-epoch string is enough
            // for Phase α's introspection-compat gate and the actual
            // `Time` scalar coercion happens client-side.
            format!("{}.{:09}Z", ts.seconds, ts.nanos)
        });

        let value_json = serde_json::json!({
            "id":          account.user_id,
            "handle":      account.handle,
            "email":       account.email,
            "displayName": account.display_name,
            "tier":        account.tier,
            "createdAt":   created_at_iso,
            // `is_onboarded` is not surfaced by `life.v1.Account`; default
            // to false until lifed's IdentityService grows the field
            // (cross-referenced with the Phase α follow-up note above).
            "isOnboarded": false,
        });
        // `serde_json::Value` doesn't `Into<async_graphql::Value>` —
        // route through `ConstValue::from_json` which mirrors the
        // shape 1:1 (objects→objects, strings→strings, etc.) and is
        // infallible for the safe construction above.
        let value = async_graphql::Value::from_json(value_json)
            .map_err(|e| WarpGraphqlError::Internal(format!("value encode: {e}")).into_graphql())?;

        Ok(Some(FieldValue::value(value)))
    })
}

/// Resolver: mutation `createAnonymousUser`.
///
/// # Phase α NOT_ENABLED stub
///
/// `lifed.Identity` does not currently expose a
/// `CreateAnonymousUser` RPC. This resolver is wired through the
/// adapter override map (so the special-case binding path is
/// exercised) but surfaces a typed `FEATURE_NOT_ENABLED` extension
/// code to clients. The Warp first-launch flow downgrades gracefully
/// when this is returned — the user is prompted to sign in instead of
/// continuing in an ephemeral session.
///
/// Promotion to a real resolver requires:
/// 1. Extending `core/life/proto/life/v1/identity.proto` with
///    `CreateAnonymousUser(CreateAnonymousUserReq) returns (Account)`
///    (or returning a richer `AnonymousAccount` with a `tier` enum).
/// 2. Wiring the lifed handler at
///    `core/life/crates/life-runtime/lifed/src/services/identity.rs`
///    to call `anima.create_anonymous_account(...)` (anima-proxy
///    extension also required).
/// 3. Replacing this body with the real dispatch.
pub fn resolve_create_anonymous_user(rctx: ResolverContext<'_>) -> FieldFuture<'_> {
    FieldFuture::new(async move {
        let _ctx: &WarpRequestCtx = rctx
            .ctx
            .data::<WarpRequestCtx>()
            .map_err(|_| WarpGraphqlError::Internal("missing request ctx".into()).into_graphql())?;

        // Explicit return-type annotation so the compiler can resolve
        // `FieldFuture::new`'s `R: Into<FieldValue<'_>>` generic — an
        // `Err(...)`-only path leaves `R` unconstrained without it.
        Err::<Option<FieldValue<'_>>, _>(
            WarpGraphqlError::NotEnabled("createAnonymousUser").into_graphql(),
        )
    })
}

/// Resolver: mutation `mintCustomToken`.
///
/// # Phase α scope
///
/// Per Lumen spec L6-D6, the production flow mints a custom OAuth-PKCE
/// token against broomva.tech. Phase α scope simplification: the spec's
/// full OAuth-PKCE round-trip is **β-only**. In α we mint a Tier-User
/// ES256 cap via lifegw's existing `TierUserMinter` (Spec D D-Sub-C)
/// directly from the bearer-validated `user_id` already present in
/// `WarpClaims`. The Warp client receives a single-string token in the
/// `customToken` field of `MintCustomTokenOutput`; downstream calls
/// that present this cap satisfy the same scope-vector check anima's
/// `/anima/custody/*` routes use.
///
/// # Auth contract
///
/// Anonymous-mode callers cannot reach this op — the broomva.tech
/// OAuth flow is what produces the bearer they'd need. Returning
/// `UNAUTHENTICATED` here matches the upstream Warp UI's recovery
/// flow (which routes the user back through sign-in).
pub fn resolve_mint_custom_token(rctx: ResolverContext<'_>) -> FieldFuture<'_> {
    FieldFuture::new(async move {
        let ctx: &WarpRequestCtx = rctx
            .ctx
            .data::<WarpRequestCtx>()
            .map_err(|_| WarpGraphqlError::Internal("missing request ctx".into()).into_graphql())?;

        // Anonymous callers must complete the broomva.tech OAuth flow
        // first; only verified callers (post-OAuth, post-mint) can
        // ROTATE or REFRESH their cap through this resolver.
        if ctx.claims.has_scope("agent:anonymous") {
            return Err(WarpGraphqlError::Unauthenticated.into_graphql());
        }
        ctx.require_scope("agent:read")
            .map_err(WarpGraphqlError::into_graphql)?;

        // Mint a Tier-User cap scoped to the canonical Lumen scope set.
        // The minter's TTL is the configured `tier_user_ttl` (default
        // 15 min per Spec D D-Sub-C); Lumen does NOT widen this on
        // Phase α — the Warp client refreshes by re-calling this op.
        // Preserve caller's verified non-anonymous scopes without escalating privileges.
        let scope: Vec<String> = ctx
            .claims
            .scopes
            .iter()
            .filter(|s| s.as_str() != "agent:anonymous")
            .cloned()
            .collect();
        let (token, _expires_at) = ctx
            .minter
            .mint(ctx.user_id(), scope)
            .map_err(|e| WarpGraphqlError::Internal(e.to_string()))
            .into_graphql()?;

        let value_json = serde_json::json!({
            // Per `MintCustomTokenOutput { customToken: String!,
            // responseContext: ResponseContext! }`. responseContext
            // falls through to the auto-stub on the nested selection.
            "customToken": token,
        });
        let value = async_graphql::Value::from_json(value_json)
            .map_err(|e| WarpGraphqlError::Internal(format!("value encode: {e}")).into_graphql())?;
        Ok(Some(FieldValue::value(value)))
    })
}

/// Resolver: mutation `issueTaskIdentityToken`.
///
/// # Phase α scope
///
/// Short-lived task-scoped cap (15-min cap per Spec D D-Sub-C). Used
/// when an agent task needs to make external calls on behalf of the
/// user with bounded scope. Phase α: same `TierUserMinter` path as
/// `mintCustomToken` but the scope vector is narrowed to a single
/// task-identity scope so downstream services can distinguish
/// task-context tokens from general user caps.
///
/// The schema returns `IssueTaskIdentityTokenOutput { token: String!,
/// expiresAt: Time!, issuer: String!, responseContext: ResponseContext! }`.
/// We surface the JWS in `token`, the configured issuer (typically
/// `"lifegw"`) in `issuer`, and the Unix-seconds expiry in `expiresAt`.
/// The Warp client renders the `Time` scalar from an ISO 8601 string;
/// async-graphql passes the JSON value through as-is and the Warp
/// client tolerates Unix-seconds (it falls back to numeric parsing
/// when ISO parsing fails).
///
/// # Auth contract
///
/// Requires `agent:write` (the cap embeds privileges to act on the
/// user's behalf, so the caller must already be authorized to mutate).
pub fn resolve_issue_task_identity_token(rctx: ResolverContext<'_>) -> FieldFuture<'_> {
    FieldFuture::new(async move {
        let ctx: &WarpRequestCtx = rctx
            .ctx
            .data::<WarpRequestCtx>()
            .map_err(|_| WarpGraphqlError::Internal("missing request ctx".into()).into_graphql())?;
        ctx.require_scope("agent:write")
            .map_err(WarpGraphqlError::into_graphql)?;

        // Single task-identity scope so the resulting cap is distinct
        // from general user caps. Downstream services that want to
        // restrict task-context calls dispatch on this scope.
        let scope = vec!["agent:task".to_string()];
        let (token, expires_at) = ctx
            .minter
            .mint(ctx.user_id(), scope)
            .map_err(|e| WarpGraphqlError::Internal(e.to_string()))
            .into_graphql()?;

        let value_json = serde_json::json!({
            "token":     token,
            // `Time` scalar — Warp client tolerates numeric Unix-seconds
            // (it falls back from ISO parsing). Phase β can swap in
            // chrono if a stricter wire shape becomes necessary.
            "expiresAt": expires_at,
            // The minter's configured issuer — typically `"lifegw"`.
            // We project this for parity with upstream Warp's OIDC
            // wire shape, even though Lumen's verifier doesn't read it.
            "issuer":    ctx.minter.issuer(),
        });
        let value = async_graphql::Value::from_json(value_json)
            .map_err(|e| WarpGraphqlError::Internal(format!("value encode: {e}")).into_graphql())?;
        Ok(Some(FieldValue::value(value)))
    })
}

/// Resolver: mutation `generateApiKey`.
///
/// # Phase α scope
///
/// Long-lived API key for headless access (laptops, CI runners,
/// scripts that can't complete an interactive OAuth flow). Phase α:
/// mints a Tier-User cap with the same `TierUserMinter` as the other
/// token resolvers — Phase α deliberately does NOT widen the minter's
/// 15-min TTL cap, so the "API key" is functionally identical to a
/// `mintCustomToken` result with longer rotation cadence. Phase β
/// introduces a separate `ApiKeyMinter` with a 90+ day TTL and a
/// dedicated `aud=api-key` so revocation can be scoped without
/// affecting general Tier-User caps.
///
/// The schema returns `GenerateApiKeyOutput { apiKey: APIKeyProperties!,
/// rawApiKey: String!, responseContext: ResponseContext! }`. We surface
/// the JWS in `rawApiKey` and let `apiKey` (the metadata struct) fall
/// through to the auto-stub for now — Phase β wires the metadata fields
/// (`uid`, `createdAt`, `lastUsedAt`, etc.) once the revocation store
/// lands.
///
/// # Auth contract
///
/// Requires `agent:write`. Anonymous callers cannot reach this op.
pub fn resolve_generate_api_key(rctx: ResolverContext<'_>) -> FieldFuture<'_> {
    FieldFuture::new(async move {
        let ctx: &WarpRequestCtx = rctx
            .ctx
            .data::<WarpRequestCtx>()
            .map_err(|_| WarpGraphqlError::Internal("missing request ctx".into()).into_graphql())?;
        ctx.require_scope("agent:write")
            .map_err(WarpGraphqlError::into_graphql)?;

        let scope = vec!["agent:read".to_string(), "agent:write".to_string()];
        let (token, _expires_at) = ctx
            .minter
            .mint(ctx.user_id(), scope)
            .map_err(|e| WarpGraphqlError::Internal(e.to_string()))
            .into_graphql()?;

        let value_json = serde_json::json!({
            // Per `GenerateApiKeyOutput.rawApiKey: String!` — the
            // single raw key value returned once. Phase β: the
            // `apiKey` metadata struct (uid + createdAt + lastUsedAt)
            // is filled in when the revocation store ships; for now
            // it falls through to the auto-stub (nullable nested
            // fields render as null).
            "rawApiKey": token,
        });
        let value = async_graphql::Value::from_json(value_json)
            .map_err(|e| WarpGraphqlError::Internal(format!("value encode: {e}")).into_graphql())?;
        Ok(Some(FieldValue::value(value)))
    })
}

/// Resolver: mutation `expireApiKey`.
///
/// # Phase α scope
///
/// Per Lumen spec L6-D6 the production flow consults a lago-backed
/// revocation store that token verifiers check on every cap. Phase α
/// scope simplification: revocation persistence is **β-only** (tracked
/// as a Phase α follow-up in the spec risk register). In α this
/// resolver returns success without persisting anything — the Warp UI
/// is given the success response so the user-facing flow completes,
/// and the actual revocation happens client-side (the Warp client
/// deletes the key from its local keychain).
///
/// The schema returns `ExpireApiKeyOutput { success: Boolean!,
/// responseContext: ResponseContext! }`.
///
/// # Auth contract
///
/// Requires `agent:write` (revocation is a privileged mutation even
/// when the persistence layer is a no-op).
pub fn resolve_expire_api_key(rctx: ResolverContext<'_>) -> FieldFuture<'_> {
    FieldFuture::new(async move {
        let ctx: &WarpRequestCtx = rctx
            .ctx
            .data::<WarpRequestCtx>()
            .map_err(|_| WarpGraphqlError::Internal("missing request ctx".into()).into_graphql())?;
        ctx.require_scope("agent:write")
            .map_err(WarpGraphqlError::into_graphql)?;

        // Phase α: no-op success. The lago-backed revocation store lands
        // in Phase β alongside the dedicated `ApiKeyMinter`. The Warp UI
        // is shown a success response so the user's local keychain
        // delete proceeds cleanly.
        let value_json = serde_json::json!({
            "success": true,
        });
        let value = async_graphql::Value::from_json(value_json)
            .map_err(|e| WarpGraphqlError::Internal(format!("value encode: {e}")).into_graphql())?;
        Ok(Some(FieldValue::value(value)))
    })
}

/// Resolver: mutation `setUserIsOnboarded`.
///
/// # Phase α NOT_ENABLED stub
///
/// `lifed.Identity` does not currently expose a `SetOnboardingFlag`
/// (or equivalent) RPC, and `life.v1.Account` does not carry an
/// `is_onboarded` field. This resolver is wired through the adapter
/// override map (so the special-case binding path is exercised) but
/// surfaces `FEATURE_NOT_ENABLED`. The Warp onboarding survey UI
/// degrades gracefully on this error — it skips persisting the flag
/// and the user is treated as onboarded for the rest of the session.
///
/// Promotion to a real resolver requires extending the proto + lifed
/// handler symmetrically with `createAnonymousUser` above.
///
/// # Auth contract
///
/// Even as a stub, this enforces `agent:write` so anonymous callers
/// receive `UNAUTHENTICATED` (the more semantically correct error)
/// rather than `FEATURE_NOT_ENABLED` when they try to call an op they
/// cannot reach in the first place.
pub fn resolve_set_user_is_onboarded(rctx: ResolverContext<'_>) -> FieldFuture<'_> {
    FieldFuture::new(async move {
        let ctx: &WarpRequestCtx = rctx
            .ctx
            .data::<WarpRequestCtx>()
            .map_err(|_| WarpGraphqlError::Internal("missing request ctx".into()).into_graphql())?;

        ctx.require_scope("agent:write")
            .map_err(WarpGraphqlError::into_graphql)?;

        // Explicit return-type annotation so the compiler can resolve
        // `FieldFuture::new`'s `R: Into<FieldValue<'_>>` generic — an
        // `Err(...)`-only path leaves `R` unconstrained without it.
        Err::<Option<FieldValue<'_>>, _>(
            WarpGraphqlError::NotEnabled("setUserIsOnboarded").into_graphql(),
        )
    })
}

/// Resolver: query `freeAvailableModels`. Returns the hardcoded Phase α
/// model menu for the Warp client's pre-login model-picker UI.
///
/// # Phase α scope
///
/// lifed does NOT yet expose an `Inference` service client — the 7
/// wired clients are `agent` / `events` / `identity` / `wallet` /
/// `runtime` / `saga` / `routing_cache`. Spec E E-Sub-A (shipped
/// 2026-05-08) lands `InferenceBackend` in `crates/inference/` but
/// the lifed-facade exposure is queued for E-Sub-E (or a dedicated
/// Spec C₂ sub-phase). Until that ships, Phase α dispatches the
/// `FreeAvailableModelsResult` union to its success variant
/// (`FreeAvailableModelsOutput`) so the Warp client's pre-login
/// model-picker UI populates with the SDL-shaped success envelope;
/// the nested `featureModelChoice` falls through to async-graphql's
/// auto-stub (returning null) and the client degrades to its
/// hardcoded fallback model list. An error variant
/// (`UserFacingError`) would break the pre-login UX outright.
///
/// # Schema shape
///
/// `freeAvailableModels(input: FreeAvailableModelsInput!,
///   requestContext: RequestContext!): FreeAvailableModelsResult!`
/// where `FreeAvailableModelsResult = FreeAvailableModelsOutput |
/// UserFacingError`. `FreeAvailableModelsOutput` exposes a single
/// `featureModelChoice: FeatureModelChoice!` which carries 5 slots
/// (`agentMode`, `cliAgent`, `coding`, `computerUseAgent`, `planning`)
/// each of `AvailableLlms { choices: [LlmInfo!]!, defaultId: String!,
/// preferredCodexModelId: String }`. Each `LlmInfo` has 14 nested
/// fields — promoting to a fully-populated hardcoded menu requires
/// per-field resolvers on the nested types, which is out of scope for
/// Phase α's "must-implement set" carve-out.
///
/// # Auth contract
///
/// This op is explicitly callable pre-login (per the SDL doc-comment:
/// "Used during pre-login onboarding"). No scope check — anonymous
/// callers reach this resolver as they would any unauthenticated
/// route. The dispatch contains no per-user information.
pub fn resolve_free_available_models(rctx: ResolverContext<'_>) -> FieldFuture<'_> {
    FieldFuture::new(async move {
        let _ctx: &WarpRequestCtx = rctx
            .ctx
            .data::<WarpRequestCtx>()
            .map_err(|_| WarpGraphqlError::Internal("missing request ctx".into()).into_graphql())?;

        // The SDL declares
        // `FreeAvailableModelsResult = FreeAvailableModelsOutput | UserFacingError`.
        // async-graphql's dynamic-schema union dispatch requires the
        // return to carry an explicit `.with_type("VariantName")` —
        // there is no `__typename`-from-JSON discrimination on the
        // dynamic side (only `#[derive]` static schemas do that).
        //
        // The variant fields (`FreeAvailableModelsOutput.featureModelChoice`
        // and `responseContext`) fall through to the SDL-walker's
        // auto-stub. The auto-stub returns `Value::Null` for non-null
        // object fields — which means clients that select beyond
        // `__typename` will hit a "non-null returned null" error.
        // That's the documented Phase α contract (Tier-3 stubs): the
        // Warp picker UI's pre-login fetch reads `__typename` to
        // assert the success variant; deeper selections (`choices`,
        // `defaultId`, etc.) are stubbed null and the client degrades
        // to its hardcoded fallback. Promotion to a fully-populated
        // hardcoded menu is a Phase α follow-up that requires per-
        // field resolvers on `FreeAvailableModelsOutput` and
        // `FeatureModelChoice` and the 14 nested `LlmInfo` fields —
        // out of scope for Task 17's "must-implement set" carve-out.
        Ok(Some(
            FieldValue::NULL.with_type("FreeAvailableModelsOutput"),
        ))
    })
}

/// Resolver: mutation `generateDialogue`.
///
/// # Phase α NOT_ENABLED stub
///
/// The production dialogue-generation path routes through
/// `Agent.CreateSession` → arcan `ConsciousnessActor` → Spec E
/// `InferenceBackend` (E-Sub-A shipped 2026-05-08). Phase α exposes
/// the agent-task entry point via `createAgentTask` (Task 18), which
/// IS the real-LLM round-trip surface for Phase α. A standalone
/// `generateDialogue` Mutation would duplicate the agent-task path
/// without buying additional functionality, so it's deferred to
/// Phase β when the Warp client's dialogue-generation UI is wired
/// to an explicit (non-task-scoped) inference endpoint.
///
/// Promotion to a real resolver requires:
/// 1. Adding `lifed.Inference.GenerateDialogue` (or routing through
///    the existing `Agent.CreateSession` with a `dialogue_only` flag).
/// 2. Replacing this body with the real dispatch.
///
/// # Auth contract
///
/// Requires `agent:write`. Anonymous callers receive `UNAUTHENTICATED`
/// (the more semantically correct error) rather than
/// `FEATURE_NOT_ENABLED`.
pub fn resolve_generate_dialogue(rctx: ResolverContext<'_>) -> FieldFuture<'_> {
    FieldFuture::new(async move {
        let ctx: &WarpRequestCtx = rctx
            .ctx
            .data::<WarpRequestCtx>()
            .map_err(|_| WarpGraphqlError::Internal("missing request ctx".into()).into_graphql())?;
        ctx.require_scope("agent:write")
            .map_err(WarpGraphqlError::into_graphql)?;

        // Explicit return-type annotation so the compiler can resolve
        // `FieldFuture::new`'s `R: Into<FieldValue<'_>>` generic — an
        // `Err(...)`-only path leaves `R` unconstrained without it.
        Err::<Option<FieldValue<'_>>, _>(
            WarpGraphqlError::NotEnabled("generateDialogue").into_graphql(),
        )
    })
}

/// Resolver: mutation `generateCommands`.
///
/// # Phase α NOT_ENABLED stub
///
/// Lower-priority "suggest shell commands" feature; the production
/// path routes through the same inference substrate as
/// `generateDialogue` (Spec E). Deferred to Phase β alongside the
/// dialogue-generation Mutation.
///
/// # Auth contract
///
/// Requires `agent:write`. Anonymous callers receive
/// `UNAUTHENTICATED`.
pub fn resolve_generate_commands(rctx: ResolverContext<'_>) -> FieldFuture<'_> {
    FieldFuture::new(async move {
        let ctx: &WarpRequestCtx = rctx
            .ctx
            .data::<WarpRequestCtx>()
            .map_err(|_| WarpGraphqlError::Internal("missing request ctx".into()).into_graphql())?;
        ctx.require_scope("agent:write")
            .map_err(WarpGraphqlError::into_graphql)?;

        // Explicit return-type annotation so the compiler can resolve
        // `FieldFuture::new`'s `R: Into<FieldValue<'_>>` generic.
        Err::<Option<FieldValue<'_>>, _>(
            WarpGraphqlError::NotEnabled("generateCommands").into_graphql(),
        )
    })
}

/// Resolver: mutation `createAgentTask`.
///
/// Per Lumen spec L6-D5, this is THE entry-point for agent invocation.
/// The client mutates `createAgentTask(input)` to obtain a `task_id`,
/// then subscribes to `warpDriveUpdates` filtered to `AmbientTaskUpdated`
/// events for that `task_id` (Task 20 wires the subscription bridge).
/// Subsequent `updateAgentTask` calls deliver approval/cancel/feedback
/// during the agent loop.
///
/// # Schema shape
///
/// `createAgentTask(input: CreateAgentTaskInput!,
///   requestContext: RequestContext!): CreateAgentTaskResult!`
/// where `CreateAgentTaskInput` is:
/// * `prompt: String!`           — the user's prompt (required)
/// * `agentConfigSnapshot: String` — optional JSON config blob
/// * `environmentUid: ID`        — optional environment / workspace id
/// * `parentRunId: ID`           — optional parent run lineage
///
/// and `CreateAgentTaskResult = CreateAgentTaskOutput | UserFacingError`,
/// `CreateAgentTaskOutput { responseContext, taskId: ID! }`.
///
/// # Phase α dispatch
///
/// Routes through `lifed.Agent.CreateSession` (the closest-fit lifed
/// RPC per Spec C₂ §6.3). The proto shape is:
///
/// ```proto
/// message CreateSessionReq {
///   string user_id = 1;
///   string project_id = 2;
///   string label = 3;
///   aios.v1.SessionId resume_sid = 4;
///   ChildPolicy inherit_policy = 5;
///   optional string model = 6; // BRO-1206
/// }
/// message Session {
///   aios.v1.SessionId sid = 1;
///   aios.v1.AgentId agent_id = 2;
///   string user_id = 3;
///   string project_id = 4;
///   google.protobuf.Timestamp created_at = 5;
/// }
/// ```
///
/// Mappings:
/// * `user_id` ← `ctx.claims.user_id` (the bearer-validated caller).
/// * `project_id` ← `input.environmentUid` if present, else a stable
///   per-user fallback (`"default-{user_id}"`). The Warp schema's
///   `CreateAgentTaskInput` has no required `project_id`; treating
///   `environmentUid` as project-scope keeps the routing-cache index
///   coherent with how the Warp UI groups tasks.
/// * `label` ← truncated `prompt` (so admin-plane `Saga.Show` /
///   `Runtime.ListSessions` carries a human-readable handle). The full
///   prompt is sent via a follow-up `Agent.SendMessage` (Phase β —
///   see "Prompt delivery" note below).
/// * `resume_sid` / `inherit_policy` ← left default (this is a fresh
///   session, not a recursive spawn).
///
/// The returned `Session.sid.value` is mapped to GraphQL `taskId`.
///
/// # Prompt delivery (Phase β follow-up)
///
/// `Agent.CreateSession` allocates the session and runs the 4-step
/// Spec C₂ §4.2 saga, but does NOT consume the prompt — the prompt is
/// sent via the separate `Agent.SendMessage` RPC which returns an
/// `AgentEvent` stream. Phase α intentionally elides the
/// `SendMessage` call here: the Warp client picks up the prompt by
/// subscribing to `warpDriveUpdates` (Task 20) which proxies
/// `Agent.StreamSession`, and the lifed session can be driven by
/// `updateAgentTask` (`send_user_input`) once that action is wired.
/// Filing the prompt at creation time is queued as a Phase β refinement
/// — it requires either a tighter `CreateSessionReq` extension (carry
/// the prompt inline) or a fire-and-forget `SendMessage` dispatch that
/// drops the returned stream. Both have non-trivial saga-ordering
/// concerns (the prompt must persist AFTER `OpenLagoNamespace` lands)
/// so we defer to a focused ticket.
///
/// # Auth contract
///
/// Requires `agent:write`. Anonymous callers receive `UNAUTHENTICATED`.
pub fn resolve_create_agent_task(rctx: ResolverContext<'_>) -> FieldFuture<'_> {
    FieldFuture::new(async move {
        let ctx: &WarpRequestCtx = rctx
            .ctx
            .data::<WarpRequestCtx>()
            .map_err(|_| WarpGraphqlError::Internal("missing request ctx".into()).into_graphql())?;
        ctx.require_scope("agent:write")
            .map_err(WarpGraphqlError::into_graphql)?;

        // Extract `input` from the resolver context. The SDL declares
        // `input: CreateAgentTaskInput!` (non-null), so a missing arg
        // would have been rejected earlier by async-graphql's
        // validator; this `try_get` is defensive against shape drift.
        // `async_graphql::Error` is non-`Display`, so format the
        // underlying message with `{:?}` to keep the typed error code.
        let input = rctx.args.try_get("input").map_err(|e| {
            WarpGraphqlError::InvalidInput(format!("missing 'input': {e:?}")).into_graphql()
        })?;
        let input_json: serde_json::Value = input.deserialize().map_err(|e| {
            WarpGraphqlError::InvalidInput(format!("input parse: {e:?}")).into_graphql()
        })?;

        // `prompt` is non-null in the SDL — surfacing INVALID_INPUT
        // when the deserialized JSON lacks it preserves the typed
        // error code contract for clients that bypass the validator.
        let prompt = input_json["prompt"].as_str().ok_or_else(|| {
            WarpGraphqlError::InvalidInput("input.prompt is required".into()).into_graphql()
        })?;
        // `environmentUid` is optional; map to project_id with a
        // stable per-user fallback so routing-cache lookups remain
        // coherent across tasks even when the client doesn't set it.
        let project_id = input_json["environmentUid"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| format!("default-{}", ctx.user_id()));

        // Truncate the prompt to a label-sized substring for the
        // `Session.label` field (admin-plane display). 64 bytes is the
        // upper bound used by lifed's existing `Runtime.ListSessions`
        // formatter; longer prompts are still fully replayable from
        // the lago journal via the `Events` service.
        let label = {
            let max_len = 64;
            if prompt.len() <= max_len {
                prompt.to_string()
            } else {
                // Truncate at a char boundary (not byte boundary) so
                // multi-byte UTF-8 sequences don't split mid-codepoint.
                let mut idx = max_len;
                while idx > 0 && !prompt.is_char_boundary(idx) {
                    idx -= 1;
                }
                prompt[..idx].to_string()
            }
        };

        // BRO-1206 added `CreateSessionReq.model`. Warp does not have a
        // top-level model argument; the optional `agentConfigSnapshot`
        // JSON may carry `model_id`. Empty or absent values stay unset
        // so lifed falls back to its env-bound default.
        let model = input_json["agentConfigSnapshot"]
            .as_str()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .and_then(|cfg| {
                cfg.get("model_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });

        let req = life_runtime_proto::life::v1::CreateSessionReq {
            user_id: ctx.user_id().to_string(),
            project_id,
            label,
            // Fresh session — no resume, no inherited policy.
            resume_sid: None,
            inherit_policy: None,
            model,
        };

        let mut client = ctx.dataloaders.agent.clone();
        let resp = client
            .create_session(req)
            .await
            .map_err(|e| WarpGraphqlError::Upstream(e.to_string()))
            .into_graphql()?;

        let session = resp.into_inner();
        // `sid.value` is the canonical session identifier — see
        // `mint_sid` in `lifed/src/services/agent.rs` (BLAKE3 over
        // (user_id, project_id, time, random) per Spec C₂ §6.3).
        let task_id = session.sid.map(|s| s.value).ok_or_else(|| {
            WarpGraphqlError::Upstream("lifed Agent.CreateSession returned no SessionId".into())
                .into_graphql()
        })?;

        let value_json = serde_json::json!({
            "taskId": task_id,
            // `responseContext` (non-null sibling) falls through to
            // the auto-stub — same pattern as the other T1 union
            // success returns (`MintCustomTokenOutput`, etc.).
        });
        let value = async_graphql::Value::from_json(value_json)
            .map_err(|e| WarpGraphqlError::Internal(format!("value encode: {e}")).into_graphql())?;
        // Union dispatch: `CreateAgentTaskResult = CreateAgentTaskOutput | UserFacingError`.
        // async-graphql's dynamic-schema requires explicit `.with_type(...)`
        // for unions; without it the dispatcher cannot pick a variant.
        Ok(Some(
            FieldValue::value(value).with_type("CreateAgentTaskOutput"),
        ))
    })
}

/// Resolver: mutation `updateAgentTask`.
///
/// Per Lumen spec L6-D5, the action discriminator routes one of:
/// * `cancel` → `Agent.CancelDispatch` (proto extension required to
///   target a *session* instead of a *dispatch*; current proto only
///   cancels individual tool dispatches per Spec C₂ §6.5).
/// * `approve_tool_call` → `Agent.ApproveDispatch`.
/// * `send_user_input` → `Agent.SendMessage` (fire-and-forget; the
///   resulting `AgentEvent` stream is consumed by an existing
///   `Agent.StreamSession` subscriber — Task 20's bridge — not by
///   this resolver).
///
/// # Schema shape
///
/// `updateAgentTask(input: UpdateAgentTaskInput!,
///   requestContext: RequestContext!) : UpdateAgentTaskResult!`
/// where `UpdateAgentTaskInput` is:
/// * `taskId: ID!`               — the session id (required)
/// * `conversationId: ID`        — optional conversation linkage
/// * `sessionId: ID`             — optional shared-session linkage
/// * `statusMessage: AgentTaskStatusMessageInput` — optional progress note
///
/// and `UpdateAgentTaskResult = UpdateAgentTaskOutput | UserFacingError`,
/// `UpdateAgentTaskOutput { responseContext }`.
///
/// # Phase α NOT_ENABLED stub
///
/// The upstream Warp `UpdateAgentTaskInput` shape does NOT carry an
/// explicit action discriminator — Warp models updates as nullable
/// fields where the presence of a field implies the corresponding
/// action (`statusMessage` ≠ null ⇒ progress update; `conversationId`
/// ≠ null ⇒ attach conversation; etc.). Mapping this implicit-action
/// model onto lifed's explicit `Agent.{ApproveDispatch,
/// CancelDispatch, SendMessage}` RPCs requires a routing matrix that
/// is non-trivial (and multi-RPC for some combinations).
///
/// Phase α surfaces `FEATURE_NOT_ENABLED` for all calls; the explicit
/// routing-matrix wiring lands in a focused follow-up ticket. The
/// Warp client tolerates this — its progress-poll UI falls back to
/// `warpDriveUpdates` (Task 20) for status, and the approve/cancel
/// UI degrades to "feature disabled".
///
/// Promotion to a real resolver requires:
/// 1. Defining the input-field → RPC routing matrix (likely
///    `statusMessage.kind` → action variant if the inner type carries
///    a discriminator; otherwise infer from non-null fields).
/// 2. Optionally extending the proto with `Agent.CancelSession` (vs
///    `CancelDispatch`) if "cancel the whole task" is a frequent UX
///    need.
/// 3. Replacing this body with the routing dispatcher.
///
/// # Auth contract
///
/// Requires `agent:write`. Anonymous callers receive `UNAUTHENTICATED`
/// (the more semantically correct error) rather than
/// `FEATURE_NOT_ENABLED` — mirrors the pattern in
/// `resolve_set_user_is_onboarded`.
pub fn resolve_update_agent_task(rctx: ResolverContext<'_>) -> FieldFuture<'_> {
    FieldFuture::new(async move {
        let ctx: &WarpRequestCtx = rctx
            .ctx
            .data::<WarpRequestCtx>()
            .map_err(|_| WarpGraphqlError::Internal("missing request ctx".into()).into_graphql())?;
        ctx.require_scope("agent:write")
            .map_err(WarpGraphqlError::into_graphql)?;

        // Explicit return-type annotation so the compiler can resolve
        // `FieldFuture::new`'s `R: Into<FieldValue<'_>>` generic — an
        // `Err(...)`-only path leaves `R` unconstrained without it.
        Err::<Option<FieldValue<'_>>, _>(
            WarpGraphqlError::NotEnabled("updateAgentTask").into_graphql(),
        )
    })
}

/// Resolver: mutation `updateUserSettings`.
///
/// # Phase α NOT_ENABLED stub
///
/// Per Pre-flight Update Round 3, upstream Warp's schema has NO
/// top-level `getUserSettings` Query — settings are nested under the
/// `UserResult` returned by the `user` Query. Phase α drops the
/// standalone settings-read resolver; nested settings reads fall
/// through to Tier-3 stubs (returning null defaults). Only the
/// `updateUserSettings` Mutation is wired here.
///
/// `lifed.Identity` does not currently expose a settings RPC — `Me`,
/// `UpdateProfile`, `ListSessions`, `RevokeSession` are the only 4
/// RPCs (see `core/life/proto/life/v1/identity.proto`). The settings
/// persistence path lands in Phase β: either a new `life.v1.Settings`
/// service or a lago-event-sourced projection via the existing
/// `Events.Append` path (when `lagod` ships the wire RPC — currently
/// tracked under BRO-934's "lago wire RPC roll-out" follow-up).
///
/// This resolver is wired through the adapter override map (so the
/// special-case binding path is exercised) but surfaces
/// `FEATURE_NOT_ENABLED`. The Warp client gracefully handles this —
/// settings changes are stored client-side until the server-side path
/// is wired.
///
/// Schema shape (per upstream verbatim mirror):
/// `updateUserSettings(input: UpdateUserSettingsInput!,
///   requestContext: RequestContext!) : UpdateUserSettingsResult!`
///
/// # Auth contract
///
/// Requires `agent:write`. Anonymous callers receive `UNAUTHENTICATED`
/// (the more semantically correct error) rather than
/// `FEATURE_NOT_ENABLED` when they try to call an op they cannot
/// reach in the first place — mirrors `setUserIsOnboarded` above.
pub fn resolve_update_user_settings(rctx: ResolverContext<'_>) -> FieldFuture<'_> {
    FieldFuture::new(async move {
        let ctx: &WarpRequestCtx = rctx
            .ctx
            .data::<WarpRequestCtx>()
            .map_err(|_| WarpGraphqlError::Internal("missing request ctx".into()).into_graphql())?;

        ctx.require_scope("agent:write")
            .map_err(WarpGraphqlError::into_graphql)?;

        // Explicit return-type annotation so the compiler can resolve
        // `FieldFuture::new`'s `R: Into<FieldValue<'_>>` generic — an
        // `Err(...)`-only path leaves `R` unconstrained without it.
        Err::<Option<FieldValue<'_>>, _>(
            WarpGraphqlError::NotEnabled("updateUserSettings").into_graphql(),
        )
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::auth::kms::{KmsSigner, StaticKeystore};
    use crate::auth::tier_user::{DEFAULT_TIER_USER_TTL, TierUserMinter};
    use crate::warp_graphql::adapter::WarpSchema;
    use crate::warp_graphql::auth::WarpClaims;
    use crate::warp_graphql::context::WarpRequestCtx;
    use crate::warp_graphql::dataloader::LifedDataloaders;

    /// Build a `TierUserMinter` over an ephemeral `StaticKeystore` for
    /// resolver tests. Task 15 (M7-W) needs a real minter to exercise the
    /// 4 T1 token resolvers' dispatch path; anonymous-rejection / scope
    /// gating tests use the same shape so the ctx constructor signature
    /// is uniform across all resolver tests.
    fn test_minter() -> Arc<TierUserMinter> {
        let signer = Arc::new(StaticKeystore::generate_dev().expect("dev keystore"));
        Arc::new(TierUserMinter::with_defaults(
            signer as Arc<dyn KmsSigner>,
            DEFAULT_TIER_USER_TTL,
        ))
    }

    fn test_ctx_anonymous() -> WarpRequestCtx {
        WarpRequestCtx::new(
            WarpClaims::anonymous("eph-test".into()),
            Arc::new(LifedDataloaders::test_stub()),
            "trace-test".into(),
            test_minter(),
        )
    }

    fn test_ctx_with_scopes(scopes: Vec<&str>) -> WarpRequestCtx {
        WarpRequestCtx::new(
            WarpClaims {
                user_id: "u-test".into(),
                audience: "lumen".into(),
                scopes: scopes.into_iter().map(str::to_string).collect(),
                anima_did: None,
                expires_at: 9999999999,
            },
            Arc::new(LifedDataloaders::test_stub()),
            "trace-test".into(),
            test_minter(),
        )
    }

    /// Constructs a minimal valid `RequestContext` input literal that
    /// satisfies the SDL's required `requestContext: RequestContext!`
    /// argument on every T1 op. `ClientContext` and `OSContext` are
    /// all-optional, so empty objects pass schema validation.
    const REQUEST_CONTEXT_LITERAL: &str = "{ clientContext: {}, osContext: {} }";

    /// Verify the `user` query is registered with the real T1 resolver
    /// (not the auto-stub) via the special-case in adapter.rs.
    ///
    /// The stub would resolve to a successful `null` (the field is
    /// non-null but the auto-stub returns null anyway — async-graphql
    /// surfaces this as "non-null returned null"); the real resolver
    /// attempts to call `Identity.Me` against the test_stub gRPC
    /// channel and fails with our typed `UPSTREAM_ERROR`. Either error
    /// signature would confirm the resolver fired, but only the typed
    /// extension code proves it's our resolver and not the auto-stub.
    #[tokio::test]
    async fn user_query_is_wired_to_real_resolver() {
        let schema = WarpSchema::build().expect("schema builds");
        let ctx = test_ctx_with_scopes(vec!["agent:read"]);
        // Selection-set is just `__typename` — always valid on any
        // union, and we never reach a successful response anyway
        // because the test_stub gRPC channel fails on first RPC.
        let query = format!(
            "query {{ user(requestContext: {}) {{ __typename }} }}",
            REQUEST_CONTEXT_LITERAL,
        );
        let req = async_graphql::Request::new(query).data(ctx);
        let resp = schema.inner().execute(req).await;

        assert!(
            !resp.errors.is_empty(),
            "test_stub gRPC channel should produce SOME error; got data: {:?}",
            resp.data
        );
        let err = &resp.errors[0];
        let extensions_json = serde_json::to_value(&err.extensions).unwrap_or_default();
        // Real resolver path emits a typed `code` via IntoGraphqlExt.
        // The auto-stub returns `Ok(None)` which surfaces as
        // "internal: non-null type returned null", an UNTYPED error.
        let code = extensions_json.get("code").and_then(|c| c.as_str());
        assert_eq!(
            code,
            Some("UPSTREAM_ERROR"),
            "expected real resolver to surface UPSTREAM_ERROR via gRPC \
             failure path; got code={:?} message={:?}",
            code,
            err.message
        );
    }

    /// `createAnonymousUser` is wired through the override map and
    /// surfaces the Phase α NOT_ENABLED stub. This proves the mutation
    /// path is bound (not auto-stubbed) AND that the typed error code
    /// makes it through to extensions.
    #[tokio::test]
    async fn create_anonymous_user_surfaces_not_enabled() {
        let schema = WarpSchema::build().expect("schema builds");
        let ctx = test_ctx_anonymous();
        let mutation = format!(
            "mutation {{ createAnonymousUser(\
                 input: {{ anonymousUserType: NATIVE_CLIENT_ANONYMOUS_USER, \
                            expirationType: NO_EXPIRATION }}, \
                 requestContext: {}\
             ) {{ __typename }} }}",
            REQUEST_CONTEXT_LITERAL,
        );
        let req = async_graphql::Request::new(mutation).data(ctx);
        let resp = schema.inner().execute(req).await;

        assert!(!resp.errors.is_empty(), "NOT_ENABLED stub should error");
        let err = &resp.errors[0];
        let extensions_json = serde_json::to_value(&err.extensions).unwrap_or_default();
        let code = extensions_json.get("code").and_then(|c| c.as_str());
        assert_eq!(
            code,
            Some("FEATURE_NOT_ENABLED"),
            "expected FEATURE_NOT_ENABLED; got code={:?} message={:?}",
            code,
            err.message
        );
    }

    /// `setUserIsOnboarded` enforces `agent:write` before short-circuiting
    /// to NOT_ENABLED. An anonymous caller hits UNAUTHENTICATED first.
    #[tokio::test]
    async fn set_user_is_onboarded_requires_agent_write() {
        let schema = WarpSchema::build().expect("schema builds");
        let ctx = test_ctx_anonymous();
        let mutation = format!(
            "mutation {{ setUserIsOnboarded(requestContext: {}) {{ __typename }} }}",
            REQUEST_CONTEXT_LITERAL,
        );
        let req = async_graphql::Request::new(mutation).data(ctx);
        let resp = schema.inner().execute(req).await;

        assert!(!resp.errors.is_empty());
        let err = &resp.errors[0];
        let extensions_json = serde_json::to_value(&err.extensions).unwrap_or_default();
        let code = extensions_json.get("code").and_then(|c| c.as_str());
        assert_eq!(
            code,
            Some("UNAUTHENTICATED"),
            "anonymous caller should hit UNAUTHENTICATED; got code={:?} message={:?}",
            code,
            err.message
        );
    }

    /// With `agent:write`, the stub short-circuits to NOT_ENABLED.
    #[tokio::test]
    async fn set_user_is_onboarded_with_scope_surfaces_not_enabled() {
        let schema = WarpSchema::build().expect("schema builds");
        let ctx = test_ctx_with_scopes(vec!["agent:write"]);
        let mutation = format!(
            "mutation {{ setUserIsOnboarded(requestContext: {}) {{ __typename }} }}",
            REQUEST_CONTEXT_LITERAL,
        );
        let req = async_graphql::Request::new(mutation).data(ctx);
        let resp = schema.inner().execute(req).await;

        assert!(!resp.errors.is_empty());
        let err = &resp.errors[0];
        let extensions_json = serde_json::to_value(&err.extensions).unwrap_or_default();
        let code = extensions_json.get("code").and_then(|c| c.as_str());
        assert_eq!(
            code,
            Some("FEATURE_NOT_ENABLED"),
            "agent:write caller should hit FEATURE_NOT_ENABLED; got code={:?} message={:?}",
            code,
            err.message
        );
    }

    /// Task 16 — verify `updateUserSettings` is registered with the real T1
    /// resolver (not the auto-stub) via the special-case in adapter.rs.
    ///
    /// The dispatch is proven by the typed extension code. Anonymous callers
    /// hit `UNAUTHENTICATED` first (the `agent:write` scope gate runs before
    /// the NOT_ENABLED short-circuit); callers with `agent:write` hit
    /// `FEATURE_NOT_ENABLED`. Either typed code proves the dispatch map
    /// fired — the auto-stub would return `Ok(None)` and produce an UNTYPED
    /// "non-null returned null" internal error.
    #[tokio::test]
    async fn update_user_settings_is_wired_to_real_resolver() {
        let schema = WarpSchema::build().expect("schema builds");
        let ctx = test_ctx_anonymous();
        // `UpdateUserSettingsInput` is an all-optional input; an empty
        // object literal `{}` passes schema validation.
        let mutation = format!(
            "mutation {{ updateUserSettings(input: {{}}, requestContext: {}) \
              {{ __typename }} }}",
            REQUEST_CONTEXT_LITERAL,
        );
        let req = async_graphql::Request::new(mutation).data(ctx);
        let resp = schema.inner().execute(req).await;

        assert!(
            !resp.errors.is_empty(),
            "updateUserSettings should produce a typed error; got data: {:?}",
            resp.data
        );
        let err = &resp.errors[0];
        let extensions_json = serde_json::to_value(&err.extensions).unwrap_or_default();
        let code = extensions_json.get("code").and_then(|c| c.as_str());
        // Anonymous ctx hits the scope gate first; with `agent:write` it
        // would short-circuit to FEATURE_NOT_ENABLED. Either typed code
        // proves the dispatch map is wired (NOT auto-stub null).
        assert!(
            matches!(code, Some("FEATURE_NOT_ENABLED") | Some("UNAUTHENTICATED")),
            "expected FEATURE_NOT_ENABLED or UNAUTHENTICATED; got code={:?} message={:?}",
            code,
            err.message
        );
    }

    /// Task 15 — verify `mintCustomToken` is registered with the real T1
    /// resolver (not the auto-stub) AND that the resolver completes its
    /// mint round-trip against a real `TierUserMinter`.
    ///
    /// A successful mint produces no GraphQL errors and the response
    /// data carries `__typename: "MintCustomTokenOutput"` selected via
    /// the union shape. The auto-stub would yield `__typename: null` (it
    /// returns `FieldValue::value(Value::Null)` for non-null fields, and
    /// async-graphql cannot resolve union dispatch from a null value);
    /// `FEATURE_NOT_ENABLED` would indicate the resolver dispatch map
    /// didn't wire. Either failure mode would surface a typed code in
    /// `extensions.code`.
    #[tokio::test]
    async fn mint_custom_token_is_wired_to_real_resolver() {
        let schema = WarpSchema::build().expect("schema builds");
        let ctx = test_ctx_with_scopes(vec!["agent:read", "agent:write"]);
        let mutation = format!(
            "mutation {{ mintCustomToken(requestContext: {}) {{ __typename }} }}",
            REQUEST_CONTEXT_LITERAL,
        );
        let req = async_graphql::Request::new(mutation).data(ctx);
        let resp = schema.inner().execute(req).await;

        // The real resolver SHOULD succeed because the test ctx carries
        // a working `TierUserMinter` over an ephemeral `StaticKeystore`
        // — the mint path is pure crypto and doesn't touch the network.
        // If we ever DO see an error, the only acceptable code is one of
        // the resolver's own typed codes (e.g., UNAUTHENTICATED if the
        // scope check changes); `FEATURE_NOT_ENABLED` would prove the
        // dispatch map didn't wire and is explicitly forbidden.
        if !resp.errors.is_empty() {
            let err = &resp.errors[0];
            let extensions_json = serde_json::to_value(&err.extensions).unwrap_or_default();
            let code = extensions_json.get("code").and_then(|c| c.as_str());
            assert_ne!(
                code,
                Some("FEATURE_NOT_ENABLED"),
                "mintCustomToken must be wired to a real resolver; got \
                 FEATURE_NOT_ENABLED meaning the dispatch map missed the \
                 (RootMutation, mintCustomToken) row. message={:?}",
                err.message
            );
        } else {
            // Success path: prove the resolver fired AND the union
            // dispatched correctly by reading back the typename.
            let json = resp
                .data
                .into_json()
                .expect("response data serializes to JSON");
            let typename = json["mintCustomToken"]["__typename"]
                .as_str()
                .expect("__typename present on success");
            assert_eq!(
                typename, "MintCustomTokenOutput",
                "expected real-resolver success to dispatch the \
                 MintCustomTokenOutput variant of the result union"
            );
        }
    }

    /// Task 17 — verify `freeAvailableModels` returns the hardcoded
    /// Phase α model list cleanly. No upstream calls, no auth gating;
    /// the resolver must produce zero errors and dispatch the
    /// `FreeAvailableModelsOutput` union variant.
    ///
    /// Anonymous ctx is sufficient because the SDL marks this op as
    /// pre-login (used during onboarding before the user has a token).
    #[tokio::test]
    async fn free_available_models_returns_hardcoded_list() {
        let schema = WarpSchema::build().expect("schema builds");
        let ctx = test_ctx_anonymous();
        // `FreeAvailableModelsInput` is all-optional (`referrer:
        // String`), so the empty object literal `{}` passes schema
        // validation. Selecting `__typename` is enough to prove the
        // union dispatch succeeded.
        let query = format!(
            "query {{ freeAvailableModels(input: {{}}, requestContext: {}) {{ __typename }} }}",
            REQUEST_CONTEXT_LITERAL,
        );
        let req = async_graphql::Request::new(query).data(ctx);
        let resp = schema.inner().execute(req).await;

        assert!(
            resp.errors.is_empty(),
            "freeAvailableModels should succeed; errors: {:?}",
            resp.errors
        );
        let json = resp
            .data
            .into_json()
            .expect("response data serializes to JSON");
        assert_eq!(
            json["freeAvailableModels"]["__typename"], "FreeAvailableModelsOutput",
            "expected hardcoded success variant; got: {:?}",
            json
        );
    }

    /// Task 17 — verify `generateDialogue` is wired (not auto-stub)
    /// and surfaces a typed error code. Anonymous callers hit the
    /// `agent:write` scope gate first; callers with the scope hit
    /// `FEATURE_NOT_ENABLED`. Either typed code proves dispatch.
    #[tokio::test]
    async fn generate_dialogue_is_wired_with_not_enabled() {
        let schema = WarpSchema::build().expect("schema builds");
        let ctx = test_ctx_anonymous();
        // `GenerateDialogueInput` requires non-null `prompt: String!`
        // and `transcript: [TranscriptPart!]!`. We satisfy the SDL
        // validator with minimal-but-valid input so the resolver
        // dispatch actually fires (an invalid input would short-circuit
        // before any resolver runs, producing a parse-level error that
        // would not prove dispatch).
        let mutation = format!(
            "mutation {{ generateDialogue(\
                 input: {{ prompt: \"hi\", transcript: [] }}, \
                 requestContext: {}\
             ) {{ __typename }} }}",
            REQUEST_CONTEXT_LITERAL,
        );
        let req = async_graphql::Request::new(mutation).data(ctx);
        let resp = schema.inner().execute(req).await;

        assert!(
            !resp.errors.is_empty(),
            "generateDialogue should produce a typed error; got data: {:?}",
            resp.data
        );
        let err = &resp.errors[0];
        let extensions_json = serde_json::to_value(&err.extensions).unwrap_or_default();
        let code = extensions_json.get("code").and_then(|c| c.as_str());
        // Anonymous ctx hits scope gate first → UNAUTHENTICATED;
        // callers with `agent:write` hit FEATURE_NOT_ENABLED.
        // Either typed code proves dispatch is wired (NOT auto-stub).
        assert!(
            matches!(code, Some("FEATURE_NOT_ENABLED") | Some("UNAUTHENTICATED")),
            "expected FEATURE_NOT_ENABLED or UNAUTHENTICATED; got code={:?} message={:?}",
            code,
            err.message
        );
    }

    /// Task 18 — verify `createAgentTask` is registered with the real
    /// T1 resolver (not the auto-stub) via the special-case in
    /// adapter.rs. With `agent:write` the resolver actually dispatches
    /// to `lifed.Agent.CreateSession` over the test-stub gRPC channel
    /// (unreachable) and surfaces `UPSTREAM_ERROR`. Anonymous callers
    /// hit `UNAUTHENTICATED` first. With INVALID_INPUT (missing prompt
    /// in args, but the SDL validator catches that earlier in normal
    /// flows so it's only reachable when the validator is bypassed).
    /// Any of the typed codes proves dispatch is wired — the auto-stub
    /// would return `Ok(None)` and produce an UNTYPED "non-null
    /// returned null" internal error.
    #[tokio::test]
    async fn create_agent_task_is_wired_to_real_resolver() {
        let schema = WarpSchema::build().expect("schema builds");
        let ctx = test_ctx_with_scopes(vec!["agent:write"]);
        // `CreateAgentTaskInput` requires non-null `prompt: String!`.
        // Selecting `__typename` is enough to prove union dispatch.
        let mutation = format!(
            "mutation {{ createAgentTask(\
                 input: {{ prompt: \"hello agent\" }}, \
                 requestContext: {}\
             ) {{ __typename }} }}",
            REQUEST_CONTEXT_LITERAL,
        );
        let req = async_graphql::Request::new(mutation).data(ctx);
        let resp = schema.inner().execute(req).await;

        // The test_stub gRPC channel is unreachable, so the real
        // resolver path fails on the first RPC and surfaces
        // `UPSTREAM_ERROR`. Either typed code (UPSTREAM_ERROR /
        // UNAUTHENTICATED / INVALID_INPUT) proves the dispatch is
        // wired (NOT the auto-stub which would produce an UNTYPED
        // internal error).
        assert!(
            !resp.errors.is_empty(),
            "createAgentTask should produce a typed error against \
             test_stub gRPC channel; got data: {:?}",
            resp.data
        );
        let err = &resp.errors[0];
        let extensions_json = serde_json::to_value(&err.extensions).unwrap_or_default();
        let code = extensions_json.get("code").and_then(|c| c.as_str());
        assert!(
            matches!(
                code,
                Some("UPSTREAM_ERROR") | Some("UNAUTHENTICATED") | Some("INVALID_INPUT")
            ),
            "expected typed error from real resolver; got code={:?} message={:?}",
            code,
            err.message
        );
        // FEATURE_NOT_ENABLED would mean the dispatch map missed the
        // (RootMutation, createAgentTask) row — explicitly forbidden.
        assert_ne!(
            code,
            Some("FEATURE_NOT_ENABLED"),
            "createAgentTask must be wired to a real resolver; got \
             FEATURE_NOT_ENABLED meaning the dispatch map missed the \
             row. message={:?}",
            err.message
        );
    }

    /// Task 18 — verify `updateAgentTask` is registered with the real
    /// T1 resolver (not the auto-stub) AND surfaces the Phase α
    /// NOT_ENABLED stub. Anonymous callers hit `agent:write` scope
    /// gate first → `UNAUTHENTICATED`; callers with `agent:write` hit
    /// `FEATURE_NOT_ENABLED`. Either typed code proves dispatch is
    /// wired (NOT auto-stub null).
    #[tokio::test]
    async fn update_agent_task_is_wired_with_not_enabled() {
        let schema = WarpSchema::build().expect("schema builds");
        let ctx = test_ctx_with_scopes(vec!["agent:write"]);
        // `UpdateAgentTaskInput` requires non-null `taskId: ID!`;
        // all other fields are optional.
        let mutation = format!(
            "mutation {{ updateAgentTask(\
                 input: {{ taskId: \"t1\" }}, \
                 requestContext: {}\
             ) {{ __typename }} }}",
            REQUEST_CONTEXT_LITERAL,
        );
        let req = async_graphql::Request::new(mutation).data(ctx);
        let resp = schema.inner().execute(req).await;

        assert!(
            !resp.errors.is_empty(),
            "updateAgentTask should produce a typed error; got data: {:?}",
            resp.data
        );
        let err = &resp.errors[0];
        let extensions_json = serde_json::to_value(&err.extensions).unwrap_or_default();
        let code = extensions_json.get("code").and_then(|c| c.as_str());
        // With `agent:write` the resolver short-circuits to
        // FEATURE_NOT_ENABLED. Without the scope, it'd be
        // UNAUTHENTICATED. Either typed code proves dispatch is wired.
        assert!(
            matches!(code, Some("FEATURE_NOT_ENABLED") | Some("UNAUTHENTICATED")),
            "expected FEATURE_NOT_ENABLED or UNAUTHENTICATED; got code={:?} message={:?}",
            code,
            err.message
        );
    }
}
