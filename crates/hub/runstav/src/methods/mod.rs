//! Every method of the hub protocol, one definition each, grouped as the hub's parts are: the hub itself
//! ([`hub`]), the gateway, its provider table and spend ([`gateway`]), agent sessions ([`agents`]), jobs ([`jobs`]), coordination
//! ([`coord`]), the graph store ([`graph`]), the settings' history ([`settings`]), the tracker for the editor
//! ([`tasks`]) and the coordination tools' sockets ([`mcp`]); the agent core's (agent system part 1): jobs
//! ([`exec`]), the permissions matrix ([`matrix`]), plans, briefs and reports ([`plans`]), records ([`records`]) and
//! time, budgets and the supervisor ([`timeline`]); the Extensions view's catalog ([`extensions`]).  [`crate::registry`] puts them in one sorted table.

pub mod agent_rows;
pub mod agent_talk;
pub mod agents;
pub mod bus;
pub mod colours;
pub mod comments;
pub mod complete;
pub mod config;
pub mod coord;
pub mod debug;
pub mod debug_bisect;
pub mod debug_fork;
pub mod debug_heap;
pub mod debug_origin;
pub mod debug_runs;
pub mod editor;
pub mod exec;
pub mod explorer;
pub mod extensions;
pub mod files;
pub mod folds;
pub mod forecast;
pub mod gateway;
pub mod graph;
pub mod history;
pub mod hub;
pub mod jobs;
pub mod jobs_q;
pub mod lanes;
pub mod lsp;
pub mod matrix;
pub mod mcp;
pub mod memory;
pub mod notebook;
pub mod orch;
pub mod outside;
pub mod packs;
pub mod pair;
pub mod past;
pub mod plans;
pub mod plugins;
pub mod queue;
pub mod records;
pub mod review;
pub mod runners;
pub mod say;
pub mod scm;
pub mod search;
pub mod services;
pub mod settings;
pub mod shelf;
pub mod streams;
pub mod tasks;
pub mod term;
pub mod timeline;
pub mod ui;
pub mod view;
pub mod work;
pub mod workbench;

use crate::registry::Method;
use crate::wire::{Error, ErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Params of a method that takes none: any keys are dropped (and listed in `ignored`).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct Empty {}

/// A params check's refusal at PATH.
pub(crate) fn invalid(path: &str, message: &str) -> Error {
    Error::new(ErrorCode::InvalidParams, message).with_path(path)
}

/// A method's `size:` as the value of [`crate::registry::Size`].
macro_rules! size_of {
    ($size:ident $({ $($sf:ident: $sv:expr),+ })?) => {
        $crate::registry::Size::$size $({ $($sf: $sv),+ })?
    };
}
pub(crate) use size_of;

/// One method's definition (`registry::Method`): the params and result types give its schemas, its typed decode
/// (wrapped in `Params::$variant`) and its result check.  `check:` adds a check of meaning after the decode.
macro_rules! method {
    (
        $name:literal, $variant:ident($params:ty) -> $result:ty,
        size: $size:ident $({ $($sf:ident: $sv:expr),+ $(,)? })?,
        classes: [$($class:ident),+], writes: $writes:expr, $(program: $program:ident $(at $place:literal)?,)?
        $(served_by: $served:ident,)? doc: $doc:literal
        $(, check: $check:expr)? $(,)?
    ) => {
        $crate::registry::Method {
            name: $name,
            classes: &[$($crate::registry::Class::$class),+],
            writes: $writes,
            from_program: $crate::methods::from_program!($($program)?),
            place: $crate::methods::place!($($($place)?)?),
            served_by: $crate::methods::served_by!($($served)?),
            size: $crate::methods::size_of!($size $({ $($sf: $sv),+ })?),
            variant: stringify!($variant),
            doc: $doc,
            params: $crate::registry::schema_of::<$params>,
            result: $crate::registry::schema_of::<$result>,
            decode: |v| {
                let (p, ignored) = $crate::registry::decode_params::<$params>(v)?;
                $( let check: fn(&$params) -> Result<(), $crate::wire::Error> = $check; check(&p)?; )?
                Ok(($crate::methods::Params::$variant(p), ignored))
            },
            check_result: $crate::registry::check_as::<$result>,
        }
    };
}
pub(crate) use method;

/// A method's `program:`: the row's word, else none.
macro_rules! from_program {
    () => {
        None
    };
    ($word:ident) => {
        Some($crate::registry::FromProgram::$word)
    };
}
pub(crate) use from_program;

/// A method's place in the editor: the row's, else none.
macro_rules! place {
    () => {
        None
    };
    ($place:literal) => {
        Some($place)
    };
}
pub(crate) use place;

/// A method's `served_by`: the service the row names, else none.
macro_rules! served_by {
    () => {
        None
    };
    ($service:ident) => {
        Some($crate::service::Service::$service)
    };
}
pub(crate) use served_by;

/// The params of every method, decoded: the variant names the method.  No `Debug`: params may hold keys and prompts.
macro_rules! params {
    ($($variant:ident($ty:ty)),+ $(,)?) => {
        pub enum Params {
            $($variant($ty)),+
        }

        impl Params {
            /// Every variant's name, one per method (`registry::Method::variant`).
            pub const VARIANTS: &'static [&'static str] = &[$(stringify!($variant)),+];

            /// This variant's name.
            pub fn variant(&self) -> &'static str {
                match self {
                    $(Params::$variant(_) => stringify!($variant)),+
                }
            }

            /// The params re-encoded: optional values that were absent or `null` are left out.
            pub fn to_value(&self) -> Value {
                match self {
                    $(Params::$variant(p) => serde_json::to_value(p)),+
                }
                .expect("params encode as JSON")
            }
        }

        /// The params as `to_value` has them (keys are exposed only while they are serialised).
        impl Serialize for Params {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                match self {
                    $(Params::$variant(p) => p.serialize(s)),+
                }
            }
        }
    };
}

params! {
    Hello(hub::HelloParams),
    Ping(Empty),
    Status(Empty),
    BrowserCheck(Empty),
    BrowserFound(Empty),
    Restart(Empty),
    Shutdown(Empty),
    Subscribe(Empty),
    EventsSince(hub::EventsSinceParams),
    EnvSet(hub::EnvSetParams),
    StallsList(Empty),
    CoordNotify(Empty),
    CardsSettle(coord::SettleParams),
    CardsHidden(Empty),
    MessagesSend(coord::SendParams),
    MessagesMark(coord::MarkParams),
    EventsAdd(coord::AddEventParams),
    ReviewMark(coord::ReviewMarkParams),
    GraphPutParsed(graph::PutParsedParams),
    GraphRecord(graph::RecordParams),
    GraphEntity(graph::EntityParams),
    GraphNeighbors(graph::NeighborsParams),
    GraphPath(graph::PathParams),
    GraphHistory(graph::HistoryParams),
    GraphRevert(graph::RevertParams),
    GraphExcise(graph::ExciseParams),
    GraphGrants(graph::GrantsParams),
    GraphProposed(graph::ProposedParams),
    GraphSql(graph::SqlParams),
    GraphExport(graph::ExportParams),
    GraphImport(graph::ImportParams),
    GraphBackup(Empty),
    GraphCompact(graph::CompactParams),
    GraphScrub(Empty),
    GraphSettings(graph::SettingsParams),
    GraphPrivacy(graph::PrivacyParams),
    SettingsRecord(settings::RecordParams),
    SettingsConfirm(settings::ConfirmParams),
    SettingsGet(settings::GetParams),
    SettingsSet(settings::SetParams),
    SettingsList(settings::ListParams),
    SettingsUnset(settings::UnsetParams),
    SettingsExplained(settings::ExplainedParams),
    TasksReady(tasks::ReadyParams),
    TasksFind(tasks::FindParams),
    TasksOutline(tasks::OutlineParams),
    TasksWrite(tasks::WriteParams),
    TasksApprove(tasks::ApproveParams),
    McpSession(mcp::SessionParams),
    McpSessionClose(mcp::SessionCloseParams),
    McpAttach(mcp::AttachParams),
    ToolsSurface(mcp::SurfaceParams),
    Spend(gateway::SpendParams),
    GatewayRegister(gateway::RegisterParams),
    GatewayUnregister(gateway::UnregisterParams),
    GatewayKeys(gateway::KeysParams),
    GatewayRevokeKey(gateway::RevokeKeyParams),
    GatewaySetBudget(gateway::SetBudgetParams),
    ConfigSettings(config::SettingsParams),
    ConfigSettingsConfirm(config::SettingsConfirmParams),
    ConfigStyle(config::StyleParams),
    ConfigChanged(Empty),
    GatewayEditorToken(Empty),
    GatewayKeysHeld(Empty),
    AgentsList(Empty),
    AgentsStart(agents::StartParams),
    AgentsGet(agents::GetParams),
    AgentsSend(agents::SendParams),
    AgentsStop(agents::StopParams),
    AgentsKill(agents::ById),
    AgentsResume(agents::ById),
    AgentsPermission(agents::PermissionParams),
    AgentsDo(agents::DoParams),
    AgentsRows(agent_rows::RowsParams),
    AgentsProfiles(agent_rows::ProfilesParams),
    AgentsForget(agent_rows::ForgetParams),
    // the review of an agent's changes and the undo of them
    ReviewFilesOf(review::ReviewFilesParams),
    ReviewFile(review::ReviewFileParams),
    ReviewKeep(review::KeepParams),
    ReviewUnkeep(review::UnkeepParams),
    ReviewUndo(review::ReviewUndoParams),
    ReviewTakeBack(review::TakeBackParams),
    ReviewKeptTexts(review::KeptTextsParams),
    ReviewKeptText(review::KeptTextParams),
    UndoCard(review::CardParams),
    UndoStart(review::StartParams),
    UndoStop(review::OperationParams),
    UndoContinue(review::OperationParams),
    UndoState(review::OperationParams),
    UndoRunsOf(Empty),
    UndoSeen(review::OperationParams),
    UndoTurns(review::SessionParams),
    UndoTold(review::SessionParams),
    UndoUntell(review::UntellParams),
    AgentsConversationList(agent_rows::ConversationsParams),
    AgentsEnded(agent_rows::EndedParams),
    AgentsConversationDelete(agent_rows::DeleteParams),
    AgentsConversationClean(agent_rows::CleanParams),
    AgentsTalkOpen(agent_talk::OpenParams),
    AgentsTalkPage(agent_talk::PageParams),
    AgentsTalkBlock(agent_talk::BlockParams),
    AgentsTalkClose(agent_talk::HolderParams),
    AgentsTalkFocus(agent_talk::HolderParams),
    PastSearch(past::PastSearch),
    PastOpen(past::PastRef),
    PastResume(past::PastResume),
    PastRescan(Empty),
    PastStatus(Empty),
    JobPropose(jobs::ProposeParams),
    JobStartTask(jobs::StartTaskParams),
    JobReassign(jobs::ReassignParams),
    JobBlock(jobs::BlockParams),
    JobUnblock(jobs::ByTask),
    JobOrder(jobs::OrderParams),
    JobApprove(jobs::WithLimits),
    JobStop(agents::ById),
    JobResume(jobs::WithLimits),
    JobCard(jobs::CardParams),
    JobReply(jobs::ReplyParams),
    JobDismiss(jobs::ByMessage),
    JobStatus(jobs::StatusParams),
    AgentsMove(agents::MoveParams),
    AgentsRole(agents::RoleParams),
    AgentsSlice(agents::SliceParams),
    AgentsEntriesSubscribe(agents::SessionRef),
    AgentsEntriesUnsubscribe(agents::SessionRef),
    AgentsToolInput(agents::ToolInputParams),
    AgentsToolOutput(agents::ToolOutputParams),
    AgentsPause(agents::ById),
    AgentsHuddleStart(agents::HuddleStart),
    AgentsHuddleGet(agents::ById),
    AgentsGrants(agents::ById),
    AgentsGrantsRevoke(agents::GrantRevoke),
    AgentsRulesPropose(agents::RuleCommand),
    AgentsRulesCard(agents::RuleAsk),
    AgentsRulesAdd(agents::RuleAdd),
    AgentsRulesList(agents::RuleFolder),
    AgentsRulesForget(agents::RuleFolder),
    AgentsRulesRemove(agents::ById),
        AgentsRulesRestore(agents::ById),
    AgentsRulesTry(agents::RuleCommand),
    AgentsWheelTake(agents::ById),
    AgentsWheelGive(agents::ById),
    AgentsWheelSaved(agents::WheelSaved),
    AgentsProbe(agents::ProbeParams),
    AgentsHookSession(agents::HookSessionParams),
    AgentsHookCall(agents::HookCallParams),
    AgentsIdCheck(Empty),
    AgentsBackgroundCancel(agents::BackgroundCancelParams),
    AgentsBackgroundOutput(agents::BackgroundOutputParams),
    AgentsContextDrop(agents::ContextDropParams),
    AgentsContextPin(agents::ContextPinParams),
    AgentsCompactPreview(agents::ById),
    AgentsConfig(agents::ConfigParams),
    AgentsExplain(agents::ExplainParams),
    AgentsTrustFolder(agents::TrustFolder),
    ExecStart(exec::StartParams),
    ExecGet(exec::ById),
    ExecList(exec::ListParams),
    ExecStop(exec::ById),
    ExecLog(exec::LogParams),
    ExecLogSubscribe(exec::LogSubscribe),
    ExecLogUnsubscribe(exec::ById),
    ExecBump(exec::ById),
    OrchEvidence(orch::ByTask),
    MatrixGet(matrix::GetParams),
    MatrixCheck(matrix::CheckParams),
    PresenceSet(matrix::PresenceParams),
    MessagesRetract(coord::RetractParams),
    PlansGet(plans::ByPlan),
    PlansWrite(plans::WriteParams),
    BriefBuild(plans::ByTask),
    BriefSet(plans::BriefSetParams),
    ReportsGet(plans::ReportsParams),
    DecisionsEffects(plans::EffectsParams),
    DecisionsAccept(plans::AcceptParams),
    TimelineGet(timeline::TimelineParams),
    BudgetGet(timeline::BudgetGetParams),
    BudgetTreePage(timeline::BudgetTreeParams),
    BudgetSet(timeline::BudgetSetParams),
    BudgetRaise(timeline::BudgetRaiseParams),
    PaceGet(timeline::PaceParams),
    ForecastGet(forecast::ForecastParams),
    ForecastPlan(forecast::ForecastPlanParams),
    ForecastStart(forecast::StartParams),
    ForecastSession(forecast::SessionForecastParams),
    ForecastAccuracy(forecast::AccuracyParams),
    SayStart(say::SayStart),
    SayRevise(say::SayRevise),
    SayEnd(say::SayById),
    RecordsImport(records::ImportParams),
    RecordsStatus(records::ByPath),
    RecordsConflict(exec::ById),
    RecordsResolve(records::ResolveParams),
    RecordsWrite(records::RecordWrite),
    RecordsRead(records::RecordRead),
    RecordsForgetRoot(records::ForgetRootParams),
    RecordsAdopt(records::AdoptParams),
    RecordsMirrors(Empty),
    RecordsSaved(records::SavedParams),
    RecordsWriteRefusal(records::WriteRefusalParams),
    RecordsClaim(records::ClaimParams),
    RecordsRelease(records::ClaimParams),
    RecordsEdited(records::EditedParams),
    QueueList(queue::QueueListParams),
    QueueWrite(queue::QueueWrite),
    LanesList(lanes::LaneList),
    LanesBrief(lanes::LaneId),
    FlakesList(Empty),
    FlakesWrite(lanes::FlakeWrite),
    RecordsMirrorKind(memory::MirrorKindParams),
    MemoryWriteOp(memory::MemoryWrite),
    MemoryReadOp(memory::MemoryRead),
    OutsideBind(outside::BindParams),
    OutsideUnbind(outside::UnbindParams),
    OutsideBindings(Empty),
    MachinesReport(work::MachineReport),
    MachinesMove(work::MoveParams),
    CommentsAdd(comments::AddParams),
    CommentsReply(comments::ReplyParams),
    CommentsList(comments::ListParams),
    CommentsResolve(comments::ResolveParams),
    MachinesList(Empty),
    WorkConclusions(work::ConclusionsParams),
    ReviewEffects(work::EffectsParams),
    AgentsPresenceSubscribe(work::PresenceSubscribe),
    AgentsPresenceGet(work::PresenceGet),
    AgentsBufferWatch(editor::BufferWatch),
    AgentsBufferUnwatch(editor::BufferUnwatch),
    WorkTargetSet(work::TargetSetParams),
    WorkFiles(work::EditedFiles),
    WorkHunks(work::HunksParams),
    WorkFileAt(work::FileAtParams),
    ViewEnv(view::ViewEnv),
    ViewResync(view::ViewResync),
    ViewAck(view::ViewAck),
    FoldsSave(folds::FoldsSave),
    FoldsLoad(folds::FoldsLoad),
    TermOpen(term::TermOpen),
    TermConfig(term::TermConfig),
    TermKey(term::TermKeyEvent),
    TermText(term::TermText),
    TermPaste(term::TermText),
    TermFocus(term::TermFocus),
    TermClipboardReply(term::TermClipboardReply),
    TermVisible(term::TermVisible),
    TermMouse(term::TermMouse),
    TermResize(term::TermResize),
    TermScroll(term::TermScroll),
    TermFetch(term::TermFetch),
    TermSearch(term::TermSearch),
    TermTextRange(term::TermTextRange),
    TermClose(term::TermClose),
    TermList(Empty),
    TermSessionEnd(term::TermSessionEnd),
    TermAttach(term::TermAttach),
    DebugConfigs(debug::DebugConfigs),
    DebugStart(debug::DebugStart),
    DebugControl(debug::DebugControl),
    DebugSelect(debug::DebugSelect),
    DebugState(debug::DebugStateOf),
    DebugProcesses(debug::DebugProcessesOf),
    DebugStack(debug::DebugStack),
    DebugChildren(debug::DebugChildren),
    DebugEvaluate(debug::DebugEvaluate),
    DebugConsole(debug::DebugConsole),
    DebugSetValue(debug::DebugSetValue),
    DebugWatch(debug::DebugWatch),
    DebugInstall(debug::DebugInstall),
    DebugSource(debug::DebugSource),
    DebugBreakpointLocations(debug::DebugBreakpointLocations),
    DebugCompletions(debug::DebugCompletions),
    DebugDisassemble(debug::DebugDisassemble),
    DebugHotReload(debug::DebugHotReload),
    DebugReadMemory(debug::DebugReadMemory),
    DebugWriteMemory(debug::DebugWriteMemory),
    DebugBreakpoints(debug::DebugBreakpoints),
    DebugRunToCursor(debug::DebugRunToCursor),
    DebugDataBreakpoint(debug::DebugDataBreakpoint),
    DebugFork(debug_fork::DebugFork),
    DebugForkRun(debug_fork::DebugForkId),
    DebugForkDrop(debug_fork::DebugForkId),
    DebugCompare(debug_fork::DebugCompare),
    DebugProbeOp(debug_runs::DebugProbeOp),
    DebugRunsList(debug_runs::DebugRunsList),
    DebugRunGet(debug_runs::DebugRunGet),
    DebugRunStop(debug_runs::DebugRunStop),
    DebugRunPin(debug_runs::DebugRunPin),
    DebugRunExport(debug_runs::DebugRunExport),
    DebugRunImport(debug_runs::DebugRunImport),
    DebugBisect(debug_bisect::DebugBisect),
    DebugBisectCancel(debug_bisect::DebugBisectId),
    DebugBisectNarrow(debug_bisect::DebugBisectId),
    DebugBisectStates(debug_bisect::DebugBisectStates),
    DebugOrigin(debug_origin::DebugOrigin),
    DebugHeap(debug_heap::DebugHeap),
    DebugHeapClose(debug_heap::DebugHeapClose),
    NotebookOpen(notebook::NotebookOpen),
    NotebookSync(notebook::NotebookCells),
    NotebookExecute(notebook::NotebookCells),
    NotebookSave(notebook::NotebookSave),
    NotebookKernels(Empty),
    NotebookStart(notebook::NotebookStart),
    NotebookRestart(notebook::NotebookId),
    NotebookShutdown(notebook::NotebookId),
    NotebookInterrupt(notebook::NotebookId),
    NotebookInput(notebook::NotebookInput),
    NotebookTail(notebook::NotebookCellRef),
    NotebookOutput(notebook::NotebookCellRef),
    NotebookLog(notebook::NotebookLogParams),
    NotebookClear(notebook::NotebookClear),
    NotebookClose(notebook::NotebookId),
    SearchQuery(search::QueryParams),
    SearchStatus(search::RootParams),
    SearchIndex(search::IndexParams),
    SearchEmbedders(Empty),
    SearchEmbedRetry(Empty),
    SearchModelDownload(search::DownloadParams),
    SearchModelDownloadStop(search::StopDownloadParams),
    SearchModelImport(search::ModelImportParams),
    SearchTextEngine(search::TextEngineParams),
    SearchTextModel(search::TextModelParams),
    SearchTyping(Empty),
    GitStage(scm::Paths),
    GitUnstage(scm::Paths),
    GitDiscard(scm::Paths),
    GitCommit(scm::Commit),
    GitUndoCommit(scm::Root),
    GitRemote(scm::Remote),
    GitRemoteStop(scm::RemoteId),
    GitBranches(scm::BranchesParams),
    GitCheckout(scm::Checkout),
    GitDeleteBranch(scm::DeleteBranch),
    GitStash(scm::Stash),
    GitChanges(scm::ChangesParams),
    GitLog(scm::LogParams),
    GitBlob(scm::BlobParams),
    SearchFiles(search::FilesParams),
    SearchSymbolAt(search::SymbolAtParams),
    SearchSymbols(search::SymbolsParams),
    SearchOutline(search::OutlineParams),
    SearchWhy(search::WhyParams),
    SearchRead(search::ReadParams),
    SearchMap(search::MapParams),
    SearchUsages(search::UsagesParams),
    SearchCommits(search::CommitsParams),
    SearchCommit(search::CommitParams),
    SearchRecent(search::RootParams),
    SearchSavedList(search::RootParams),
    SearchSavedPut(search::SavedPutParams),
    SearchSavedDelete(search::SavedNameParams),
    SearchSavedShare(search::SavedNameParams),
    SearchScopeBases(search::RootParams),
    SearchExport(search::ExportParams),
    SearchImport(search::ImportParams),
    SearchList(search::ListParams),
    SearchPause(search::ManageParams),
    SearchExtraGpus(search::ExtraGpusParams),
    SearchBypassDeny(search::BypassDenyParams),
    SearchResume(search::ManageParams),
    SearchStop(search::ManageParams),
    SearchDelete(search::DeleteParams),
    SearchForgetPin(search::ForgetPinParams),
    SearchPacksReload(Empty),
    EmbedServeStart(search::ServeStartParams),
    EmbedServeStop(Empty),
    EmbedServeToken(Empty),
    ServicesList(Empty),
    ServicesRestart(crate::methods::services::RestartParams),
    RunnersList(Empty),
    RunnersProbeHost(runners::ProbeParams),
    RunnersAdd(runners::AddParams),
    RunnersCheck(runners::ByName),
    RunnersBench(runners::ByName),
    RunnersUpgrade(runners::ByName),
    RunnersSet(runners::SetParams),
    HistoryRevertPreview(history::RevertPreviewParams),
    HistoryRevertApply(history::RevertApplyParams),
    HistoryFork(history::ForkParams),
    HistoryForkDrop(history::ForkDropParams),
    HistoryCompare(history::CompareParams),
    HistoryBlame(history::BlameParams),
    HistoryMarks(history::MarksParams),
    HistoryForgetText(history::ForgetTextParams),
    HistoryHunks(history::BranchHunksParams),
    GitBlame(history::GitBlameParams),
    GitBlameLine(history::GitBlameLineParams),
    HistoryLinePositions(history::LinePositionsParams),
    HistoryEolFit(history::EolFitParams),
    GitStageHunk(history::StageHunkParams),
    HistoryHunksHead(history::HeadHunksParams),
    HistoryTake(history::TakeParams),
    HistoryRedo(history::RedoParams),
    HistoryOpHunks(history::OpHunksParams),
    HistoryProvenance(history::ProvenanceParams),
    HistoryRevertHunk(history::RevertHunkParams),
    RunnersUnbench(runners::ByName),
    RunnersPause(runners::ByName),
    RunnersResume(runners::ByName),
    RunnersFeature(runners::FeatureParams),
    RunnersRemove(runners::RemoveParams),
    ExtensionsSearch(extensions::SearchParams),
    ExtensionsDetails(extensions::DetailsParams),
    ExtensionsModules(extensions::ModulesParams),
    ExtensionsRecommended(extensions::RecommendedParams),
    PluginsList(Empty),
    PluginsApprove(plugins::ApproveParams),
    PluginsDisable(plugins::DisableParams),
    PacksList(Empty),
    PacksAdd(packs::AddParams),
    PacksInstall(packs::InstallParams),
    PacksRemove(packs::RemoveParams),
    PacksMissing(packs::MissingParams),
    ExtensionsShelf(Empty),
    ExtensionsRefresh(Empty),
    ExtensionsMissing(shelf::ProjectParams),
    ExtensionsInstall(shelf::ShelfInstall),
    ExtensionsUpdate(shelf::ShelfUpdate),
    ExtensionsInspect(shelf::ShelfInspect),
    ExtensionsAdd(shelf::ShelfAdd),
    ExtensionsPage(shelf::ShelfId),
    ExtensionsBack(shelf::ShelfId),
    ExtensionsRemove(shelf::ShelfRemove),
    ExtensionsStop(Empty),
    ColoursOpen(colours::ColoursOpen),
    ColoursRows(colours::ColoursRows),
    ColoursClose(colours::ColoursClose),
    LspDefinition(lsp::PlaceParams),
    LspReferences(lsp::ReferencesParams),
    LspHover(lsp::PlaceParams),
    LspCompletion(lsp::PlaceParams),
    LspResolve(lsp::ResolveParams),
    LspSignature(lsp::PlaceParams),
    LspDiagnostics(lsp::FileParams),
    LspFormat(lsp::FormatParams),
    LspActions(lsp::ActionsParams),
    LspRename(lsp::RenameParams),
    CompleteText(complete::TextParams),
    CompleteCancel(Empty),
    LspHold(lsp::HoldParams),
    ServersList(Empty),
    ServersStart(lsp::ServerParams),
    ServersStop(lsp::ServerParams),
    RunnersKeys(runners::KeysParams),
    RunnersKeysHeld(Empty),
    RunnersAudit(runners::AuditParams),
    JobsProjectAdd(jobs_q::ProjectAddParams),
    JobsProjectList(Empty),
    JobsProjectRemove(jobs_q::ProjectRemoveParams),
    JobsAllow(jobs_q::AllowParams),
    JobsMove(jobs_q::MoveJobParams),
    JobsForce(jobs_q::ForceParams),
    JobsPause(jobs_q::PauseParams),
    JobsResume(jobs_q::PauseParams),
    JobsPriority(jobs_q::PriorityParams),
    JobsProjectSend(jobs_q::ProjectSendParams),
    PairAnswer(pair::PairAnswer),
    PairReadAnswer(pair::PairReadAnswer),
    PairOpen(pair::OpenParams),
    PairClosed(pair::ClosedParams),
    PairOpenSet(pair::OpenSetParams),
    AgentsPair(pair::PairToggle),
    AgentsFollow(editor::FollowParams),
    AgentsUnfollow(editor::UnfollowParams),
    // a runner's disk (runners W1, §4.8)
    RunnersDisk(runners::DiskParams),
    RunnersDiskWhy(runners::DiskWhyParams),
    RunnersNet(runners::NetParams),
    RunnersReclaim(runners::ReclaimParams),
    RunnersTelemetrySubscribe(runners::TelemetrySubscribe),
    RunnersTelemetryRange(runners::TelemetryRange),
    RunnersPin(runners::PinParams),
    // runner jobs (runners lane A2): checks, status, why, pins, artifacts
    JobsCheck(runners::CheckParams),
    JobsCheckState(runners::CheckRef),
    JobsChecks(runners::ChecksParams),
    JobsStatus(runners::JobsStatusParams),
    JobsWhy(exec::ById),
    JobsReads(runners::ReadsParams),
    JobsTests(runners::TestsParams),
    JobsTestsSubscribe(runners::TestsSubscribe),
    JobsTestsUnsubscribe(runners::TestsSubscribe),
    JobsHistory(runners::HistoryParams),
    JobsDisk(runners::DiskLearnedParams),
    JobsPeaks(runners::PeaksParams),
    JobsPin(runners::JobsPinParams),
    JobsArtifacts(runners::ArtifactsParams),
    JobsRetire(runners::RetireParams),
    JobsGreen(runners::GreenParams),
    JobsOutput(runners::OutputParams),
    JobsRecordsPrune(Empty),
    JobsRecordsForget(runners::RecordsForgetParams),
    // the resource graph and this machine's switches (runners lane C2: Tasks 33 and 39)
    RunnersGraph(runners::GraphParams),
    RunnersWhy(runners::RunnerWhyParams),
    RunnersUses(runners::RunnerUsesParams),
    RunnersSwitch(runners::SwitchParams),
    // the change bus (data-flow design §3)
    BusSubscribe(bus::SubscribeParams),
    BusUnsubscribe(Empty),
    BusHeads(Empty),
    // the streams (the editing model, Batch 6)
    StreamsOpen(streams::OpenParams),
    StreamsFork(streams::ForkParams),
    StreamsMerge(streams::MergeParams),
    StreamsList(streams::ListParams),
    StreamsStatus(streams::StatusParams),
    StreamsEvents(streams::EventsParams),
    StreamsText(streams::TextParams),
    StreamsUndo(streams::UndoParams),
    StreamsResolve(streams::ResolveParams),
    StreamsJournal(streams::JournalParams),
    StreamsSettingsSet(streams::SettingSetParams),
    StreamsSettings(streams::StreamRef),
    StreamsEdit(streams::EditParams),
    ChangeEdit(workbench::WorkbenchParams),
    ChangePatch(workbench::WorkbenchParams),
    ChangeReplace(workbench::WorkbenchParams),
    ChangeRename(workbench::WorkbenchParams),
    ChangeImports(workbench::WorkbenchParams),
    ChangeSignature(workbench::WorkbenchParams),
    ChangeMove(workbench::WorkbenchParams),
    TxCheck(workbench::WorkbenchParams),
    TxCommit(workbench::WorkbenchParams),
    TxDiscard(workbench::WorkbenchParams),
    TxRebase(workbench::WorkbenchParams),
    TxStatus(workbench::WorkbenchParams),
    TxHolds(workbench::HoldsParams),
    AgentsCanAnswer(workbench::CanAnswerParams),
    // the UI's agent API: the editor's answer to an agent's call
    UiAnswered(ui::Answered),
    // the Explorer's listing of one folder
    ExplorerList(explorer::ListParams),
    // whether files are private: the deny list's word and git's
    FilesPrivate(files::PrivateParams),
}

/// Every method, in no order.
pub(crate) fn all() -> Vec<Method> {
    let mut v = hub::methods();
    v.extend(coord::methods());
    v.extend(graph::methods());
    v.extend(settings::methods());
    v.extend(config::methods());
    v.extend(tasks::methods());
    v.extend(mcp::methods());
    v.extend(gateway::methods());
    v.extend(agents::methods());
    v.extend(agent_rows::methods());
    v.extend(agent_talk::methods());
    v.extend(jobs::methods());
    v.extend(exec::methods());
    v.extend(orch::methods());
    v.extend(matrix::methods());
    v.extend(plans::methods());
    v.extend(timeline::methods());
    v.extend(forecast::methods());
    v.extend(say::methods());
    v.extend(records::methods());
    v.extend(queue::methods());
    v.extend(lanes::methods());
    v.extend(memory::methods());
    v.extend(comments::methods());
    v.extend(past::methods());
    v.extend(work::methods());
    v.extend(view::methods());
    v.extend(term::methods());
    v.extend(editor::methods());
    v.extend(folds::methods());
    v.extend(search::methods());
    v.extend(scm::methods());
    v.extend(runners::methods());
    v.extend(services::methods());
    v.extend(jobs_q::methods());
    v.extend(extensions::methods());
    v.extend(packs::methods());
    v.extend(shelf::methods());
    v.extend(colours::methods());
    v.extend(lsp::methods());
    v.extend(complete::methods());
    v.extend(plugins::methods());
    v.extend(history::methods());
    v.extend(review::methods());
    v.extend(pair::methods());
    v.extend(debug::methods());
    v.extend(debug_fork::methods());
    v.extend(debug_runs::methods());
    v.extend(debug_bisect::methods());
    v.extend(debug_origin::methods());
    v.extend(debug_heap::methods());
    v.extend(notebook::methods());
    v.extend(outside::methods());
    v.extend(bus::methods());
    v.extend(streams::methods());
    v.extend(workbench::methods());
    v.extend(ui::methods());
    v.extend(explorer::methods());
    v.extend(files::methods());
    v
}

#[cfg(test)]
mod tests {
    use crate::registry::find;
    use serde_json::json;

    #[test]
    fn params_serialize_as_to_value_has_them() {
        for (method, params) in [
            ("gateway/keys", json!({"keys": {"openrouter": "sk-x"}})),
            ("job/stop", json!({"id": "j", "x": 1})),
            ("spend", json!({})),
        ] {
            let (p, _) = (find(method).unwrap().decode)(&params).unwrap();
            assert_eq!(serde_json::to_value(&p).unwrap(), p.to_value(), "{method}");
        }
    }
}
