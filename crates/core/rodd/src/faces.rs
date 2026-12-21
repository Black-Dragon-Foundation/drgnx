// This table is the source of the faces: no generator writes it. Change it by hand (docs/develop/design-system.md).
//! Every face drgnx defines, by name: a renamed or removed face is a compile error where Rust names it.
//! Rows still carry face names as strings (`FaceId::TextMuted.name()`) (`docs/develop/design-system.md`). Numbered families (`drgnx-agent-1`...) are arrays indexed by the number
//! less the first (`FaceId::AGENT[0]` is `drgnx-agent-1`, `FaceId::TERM_COLOR[0]` is `drgnx-term-color-0`).

/// A face drgnx defines, or one of the standard faces a view patch may name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FaceId {
    /// `default`
    Default,
    /// `bold`
    Bold,
    /// `italic`
    Italic,
    /// `shadow`
    Shadow,
    /// `error`
    Error,
    /// `warning`
    Warning,
    /// `success`
    Success,
    /// `link`
    Link,
    /// `highlight`
    Highlight,
    /// `drgnx-agents-hooks-refused`
    AgentsHooksRefused,
    /// `drgnx-agents-hooks-note`
    AgentsHooksNote,
    /// `drgnx-agents-hooks-changed`
    AgentsHooksChanged,
    /// `drgnx-agents-hooks-busy`
    AgentsHooksBusy,
    /// `drgnx-context-system`
    ContextSystem,
    /// `drgnx-context-tools`
    ContextTools,
    /// `drgnx-context-files`
    ContextFiles,
    /// `drgnx-context-tool-output`
    ContextToolOutput,
    /// `drgnx-context-conversation`
    ContextConversation,
    /// `drgnx-context-free`
    ContextFree,
    /// `drgnx-surface-gap`
    SurfaceGap,
    /// `drgnx-surface-panel`
    SurfacePanel,
    /// `drgnx-surface-raised`
    SurfaceRaised,
    /// `drgnx-surface-overlay`
    SurfaceOverlay,
    /// `drgnx-text-muted`
    TextMuted,
    /// `drgnx-text-subtle`
    TextSubtle,
    /// `drgnx-text-disabled`
    TextDisabled,
    /// `drgnx-border`
    Border,
    /// `drgnx-border-strong`
    BorderStrong,
    /// `drgnx-border-subtle`
    BorderSubtle,
    /// `drgnx-accent`
    Accent,
    /// `drgnx-hover`
    Hover,
    /// `drgnx-selected`
    Selected,
    /// `drgnx-selected-quiet`
    SelectedQuiet,
    /// `drgnx-selected-inactive`
    SelectedInactive,
    /// `drgnx-row-selected`
    RowSelected,
    /// `drgnx-selected-secondary`
    SelectedSecondary,
    /// `drgnx-focus`
    Focus,
    /// `drgnx-status-attention`
    StatusAttention,
    /// `drgnx-chip-attention`
    ChipAttention,
    /// `drgnx-tint-warn`
    TintWarn,
    /// `drgnx-control`
    Control,
    /// `drgnx-control-primary`
    ControlPrimary,
    /// `drgnx-pill`
    Pill,
    /// `drgnx-pill-on`
    PillOn,
    /// `drgnx-focus-line`
    FocusLine,
    /// `drgnx-pill-accent`
    PillAccent,
    /// `drgnx-pill-agent`
    PillAgent,
    /// `drgnx-agent-1`
    Agent1,
    /// `drgnx-agent-2`
    Agent2,
    /// `drgnx-agent-3`
    Agent3,
    /// `drgnx-agent-4`
    Agent4,
    /// `drgnx-agent-5`
    Agent5,
    /// `drgnx-agent-6`
    Agent6,
    /// `drgnx-agent-7`
    Agent7,
    /// `drgnx-agent-8`
    Agent8,
    /// `drgnx-agent-9`
    Agent9,
    /// `drgnx-agent-10`
    Agent10,
    /// `drgnx-agent-11`
    Agent11,
    /// `drgnx-agent-12`
    Agent12,
    /// `drgnx-control-hidden`
    ControlHidden,
    /// `drgnx-hover-row`
    HoverRow,
    /// `drgnx-history-compare-heading`
    HistoryCompareHeading,
    /// `drgnx-history-compare-by`
    HistoryCompareBy,
    /// `drgnx-history-heading`
    HistoryHeading,
    /// `drgnx-history-effect`
    HistoryEffect,
    /// `drgnx-history-label`
    HistoryLabel,
    /// `drgnx-marks-added`
    MarksAdded,
    /// `drgnx-marks-changed`
    MarksChanged,
    /// `drgnx-marks-deleted`
    MarksDeleted,
    /// `drgnx-marks-error`
    MarksError,
    /// `drgnx-marks-warning`
    MarksWarning,
    /// `drgnx-marks-info`
    MarksInfo,
    /// `drgnx-marks-hit`
    MarksHit,
    /// `drgnx-marks-bookmark`
    MarksBookmark,
    /// `drgnx-marks-symbol`
    MarksSymbol,
    /// `drgnx-marks-agent`
    MarksAgent,
    /// `drgnx-modal-normal`
    ModalNormal,
    /// `drgnx-modal-insert`
    ModalInsert,
    /// `drgnx-modal-visual`
    ModalVisual,
    /// `drgnx-modal-emacs`
    ModalEmacs,
    /// `drgnx-palette-footer`
    PaletteFooter,
    /// `drgnx-keycap`
    Keycap,
    /// `drgnx-palette-group`
    PaletteGroup,
    /// `drgnx-palette-match`
    PaletteMatch,
    /// `drgnx-palette-asked`
    PaletteAsked,
    /// `drgnx-quick-open-match`
    QuickOpenMatch,
    /// `drgnx-ruler-view`
    RulerView,
    /// `drgnx-say-label`
    SayLabel,
    /// `drgnx-say-agent`
    SayAgent,
    /// `drgnx-say-warning`
    SayWarning,
    /// `drgnx-sheet-heading`
    SheetHeading,
    /// `drgnx-trust-restricted`
    TrustRestricted,
    /// `drgnx-ui-text`
    UiText,
    /// `drgnx-ui-heading`
    UiHeading,
    /// `drgnx-ui-caption`
    UiCaption,
    /// `drgnx-ui-title`
    UiTitle,
    /// `drgnx-code-small`
    CodeSmall,
    /// `drgnx-agent-prose`
    AgentProse,
    /// `drgnx-terminal`
    Terminal,
    /// `drgnx-status-ok`
    StatusOk,
    /// `drgnx-status-info`
    StatusInfo,
    /// `drgnx-status-warn`
    StatusWarn,
    /// `drgnx-status-fail`
    StatusFail,
    /// `drgnx-status-needs-you`
    StatusNeedsYou,
    /// `drgnx-ui-button`
    UiButton,
    /// `drgnx-ui-button-primary`
    UiButtonPrimary,
    /// `drgnx-ui-close`
    UiClose,
    /// `drgnx-buffers-close`
    BuffersClose,
    /// `drgnx-buffers-modified`
    BuffersModified,
    /// `drgnx-buffers-active`
    BuffersActive,
    /// `drgnx-chrome-crumb`
    ChromeCrumb,
    /// `drgnx-explorer-root`
    ExplorerRoot,
    /// `drgnx-explorer-directory`
    ExplorerDirectory,
    /// `drgnx-explorer-file`
    ExplorerFile,
    /// `drgnx-explorer-guide`
    ExplorerGuide,
    /// `drgnx-explorer-selected`
    ExplorerSelected,
    /// `drgnx-git-modified`
    GitModified,
    /// `drgnx-git-added`
    GitAdded,
    /// `drgnx-git-deleted`
    GitDeleted,
    /// `drgnx-git-conflict`
    GitConflict,
    /// `drgnx-git-ignored`
    GitIgnored,
    /// `drgnx-grid-drop`
    GridDrop,
    /// `drgnx-outline-current`
    OutlineCurrent,
    /// `drgnx-view-match`
    ViewMatch,
    /// `drgnx-view-chain`
    ViewChain,
    /// `drgnx-view-lit`
    ViewLit,
    /// `drgnx-view-stale`
    ViewStale,
    /// `drgnx-view-selected`
    ViewSelected,
    /// `drgnx-term-color-0`
    TermColor0,
    /// `drgnx-term-color-1`
    TermColor1,
    /// `drgnx-term-color-2`
    TermColor2,
    /// `drgnx-term-color-3`
    TermColor3,
    /// `drgnx-term-color-4`
    TermColor4,
    /// `drgnx-term-color-5`
    TermColor5,
    /// `drgnx-term-color-6`
    TermColor6,
    /// `drgnx-term-color-7`
    TermColor7,
    /// `drgnx-term-color-8`
    TermColor8,
    /// `drgnx-term-color-9`
    TermColor9,
    /// `drgnx-term-color-10`
    TermColor10,
    /// `drgnx-term-color-11`
    TermColor11,
    /// `drgnx-term-color-12`
    TermColor12,
    /// `drgnx-term-color-13`
    TermColor13,
    /// `drgnx-term-color-14`
    TermColor14,
    /// `drgnx-term-color-15`
    TermColor15,
    /// `drgnx-term-faint`
    TermFaint,
    /// `drgnx-term-bold`
    TermBold,
    /// `drgnx-wb-bar`
    WbBar,
    /// `drgnx-wb-section`
    WbSection,
    /// `drgnx-wb-island-title`
    WbIslandTitle,
    /// `drgnx-wb-island-control`
    WbIslandControl,
    /// `drgnx-fold-summary`
    FoldSummary,
    /// `drgnx-fold-name`
    FoldName,
    /// `drgnx-minimap-peek-header`
    MinimapPeekHeader,
    /// `drgnx-minimap-label`
    MinimapLabel,
    /// `drgnx-sticky`
    Sticky,
    /// `drgnx-sticky-line`
    StickyLine,
    /// `drgnx-marks-pin`
    MarksPin,
    /// `drgnx-blame`
    Blame,
    /// `drgnx-debug-bisect-good`
    DebugBisectGood,
    /// `drgnx-debug-bisect-bad`
    DebugBisectBad,
    /// `drgnx-debug-bisect-skip`
    DebugBisectSkip,
    /// `drgnx-debug-console-stderr`
    DebugConsoleStderr,
    /// `drgnx-debug-console-important`
    DebugConsoleImportant,
    /// `drgnx-debug-console-console`
    DebugConsoleConsole,
    /// `drgnx-debug-console-input`
    DebugConsoleInput,
    /// `drgnx-debug-console-result`
    DebugConsoleResult,
    /// `drgnx-debug-console-logpoint`
    DebugConsoleLogpoint,
    /// `drgnx-debug-console-source`
    DebugConsoleSource,
    /// `drgnx-debug-console-time`
    DebugConsoleTime,
    /// `drgnx-debug-console-count`
    DebugConsoleCount,
    /// `drgnx-debug-console-stale`
    DebugConsoleStale,
    /// `drgnx-debug-console-prompt`
    DebugConsolePrompt,
    /// `drgnx-debug-console-bold`
    DebugConsoleBold,
    /// `drgnx-debug-console-faint`
    DebugConsoleFaint,
    /// `drgnx-debug-console-italic`
    DebugConsoleItalic,
    /// `drgnx-debug-console-underline`
    DebugConsoleUnderline,
    /// `drgnx-debug-disassembly-address`
    DebugDisassemblyAddress,
    /// `drgnx-debug-disassembly-bytes`
    DebugDisassemblyBytes,
    /// `drgnx-debug-disassembly-source`
    DebugDisassemblySource,
    /// `drgnx-debug-disassembly-mnemonic`
    DebugDisassemblyMnemonic,
    /// `drgnx-debug-disassembly-register`
    DebugDisassemblyRegister,
    /// `drgnx-debug-disassembly-symbol`
    DebugDisassemblySymbol,
    /// `drgnx-debug-disassembly-place`
    DebugDisassemblyPlace,
    /// `drgnx-debug-disassembly-step`
    DebugDisassemblyStep,
    /// `drgnx-debug-fork-same`
    DebugForkSame,
    /// `drgnx-debug-fork-differs`
    DebugForkDiffers,
    /// `drgnx-debug-fork-heading`
    DebugForkHeading,
    /// `drgnx-debug-breakpoint`
    DebugBreakpoint,
    /// `drgnx-debug-unverified`
    DebugUnverified,
    /// `drgnx-debug-hover`
    DebugHover,
    /// `drgnx-debug-stopped`
    DebugStopped,
    /// `drgnx-debug-frame`
    DebugFrame,
    /// `drgnx-debug-exception`
    DebugException,
    /// `drgnx-debug-agent-ring`
    DebugAgentRing,
    /// `drgnx-debug-stopped-line`
    DebugStoppedLine,
    /// `drgnx-debug-frame-line`
    DebugFrameLine,
    /// `drgnx-debug-exception-line`
    DebugExceptionLine,
    /// `drgnx-debug-exception-card`
    DebugExceptionCard,
    /// `drgnx-debug-exception-title`
    DebugExceptionTitle,
    /// `drgnx-debug-exception-hint`
    DebugExceptionHint,
    /// `drgnx-debug-breakpoint-inline`
    DebugBreakpointInline,
    /// `drgnx-debug-ruler-breakpoint`
    DebugRulerBreakpoint,
    /// `drgnx-debug-ruler-unverified`
    DebugRulerUnverified,
    /// `drgnx-debug-ruler-stop`
    DebugRulerStop,
    /// `drgnx-debug-breakpoint-candidate`
    DebugBreakpointCandidate,
    /// `drgnx-debug-inline-value`
    DebugInlineValue,
    /// `drgnx-debug-inline-value-changed`
    DebugInlineValueChanged,
    /// `drgnx-debug-heap-card`
    DebugHeapCard,
    /// `drgnx-debug-heap-title`
    DebugHeapTitle,
    /// `drgnx-debug-heap-type`
    DebugHeapType,
    /// `drgnx-debug-heap-name`
    DebugHeapName,
    /// `drgnx-debug-heap-value`
    DebugHeapValue,
    /// `drgnx-debug-heap-string`
    DebugHeapString,
    /// `drgnx-debug-heap-reference`
    DebugHeapReference,
    /// `drgnx-debug-heap-cut`
    DebugHeapCut,
    /// `drgnx-debug-heap-changed`
    DebugHeapChanged,
    /// `drgnx-debug-heap-gone`
    DebugHeapGone,
    /// `drgnx-debug-hypothesis-open`
    DebugHypothesisOpen,
    /// `drgnx-debug-hypothesis-confirmed`
    DebugHypothesisConfirmed,
    /// `drgnx-debug-hypothesis-rejected`
    DebugHypothesisRejected,
    /// `drgnx-debug-memory-address`
    DebugMemoryAddress,
    /// `drgnx-debug-memory-unreadable`
    DebugMemoryUnreadable,
    /// `drgnx-debug-memory-cursor`
    DebugMemoryCursor,
    /// `drgnx-debug-share-warning`
    DebugShareWarning,
    /// `drgnx-debug-share-warning-icon`
    DebugShareWarningIcon,
    /// `drgnx-debug-share-code`
    DebugShareCode,
    /// `drgnx-debug-share-code-edge`
    DebugShareCodeEdge,
    /// `drgnx-debug-share-label`
    DebugShareLabel,
    /// `drgnx-debug-share-path`
    DebugSharePath,
    /// `drgnx-debug-share-note`
    DebugShareNote,
    /// `drgnx-debug-probe`
    DebugProbe,
    /// `drgnx-debug-probe-values`
    DebugProbeValues,
    /// `drgnx-debug-timeline-head`
    DebugTimelineHead,
    /// `drgnx-debug-timeline-dim`
    DebugTimelineDim,
    /// `drgnx-debug-timeline-step`
    DebugTimelineStep,
    /// `drgnx-debug-timeline-current`
    DebugTimelineCurrent,
    /// `drgnx-debug-past-banner`
    DebugPastBanner,
    /// `drgnx-debug-past-line`
    DebugPastLine,
    /// `drgnx-debug-not-what-ran`
    DebugNotWhatRan,
    /// `drgnx-debug-view-section`
    DebugViewSection,
    /// `drgnx-debug-view-scope`
    DebugViewScope,
    /// `drgnx-debug-view-name`
    DebugViewName,
    /// `drgnx-debug-view-value`
    DebugViewValue,
    /// `drgnx-debug-view-string`
    DebugViewString,
    /// `drgnx-debug-view-number`
    DebugViewNumber,
    /// `drgnx-debug-view-type`
    DebugViewType,
    /// `drgnx-debug-view-changed`
    DebugViewChanged,
    /// `drgnx-debug-view-error`
    DebugViewError,
    /// `drgnx-debug-view-link`
    DebugViewLink,
    /// `drgnx-debug-view-chip`
    DebugViewChip,
    /// `drgnx-debug-view-chip-quiet`
    DebugViewChipQuiet,
    /// `drgnx-debug-view-place`
    DebugViewPlace,
    /// `drgnx-debug-view-condition`
    DebugViewCondition,
    /// `drgnx-debug-view-current`
    DebugViewCurrent,
    /// `drgnx-debug-view-tick`
    DebugViewTick,
    /// `drgnx-debug-view-breakpoint`
    DebugViewBreakpoint,
    /// `drgnx-debug-view-breakpoint-off`
    DebugViewBreakpointOff,
    /// `drgnx-debug-view-guide`
    DebugViewGuide,
    /// `drgnx-debug-view-dim`
    DebugViewDim,
    /// `drgnx-debug-view-start`
    DebugViewStart,
    /// `drgnx-debug-view-picker`
    DebugViewPicker,
    /// `drgnx-debug-tip-name`
    DebugTipName,
    /// `drgnx-debug-tip-number`
    DebugTipNumber,
    /// `drgnx-debug-tip-string`
    DebugTipString,
    /// `drgnx-debug-tip-value`
    DebugTipValue,
    /// `drgnx-debug-tip-type`
    DebugTipType,
    /// `drgnx-hunk-added`
    HunkAdded,
    /// `drgnx-hunk-changed`
    HunkChanged,
    /// `drgnx-hunk-deleted`
    HunkDeleted,
    /// `drgnx-notebook-cell`
    NotebookCell,
    /// `drgnx-notebook-cell-selected`
    NotebookCellSelected,
    /// `drgnx-notebook-head`
    NotebookHead,
    /// `drgnx-notebook-prompt`
    NotebookPrompt,
    /// `drgnx-notebook-run-button`
    NotebookRunButton,
    /// `drgnx-notebook-tool`
    NotebookTool,
    /// `drgnx-notebook-chip`
    NotebookChip,
    /// `drgnx-notebook-panel`
    NotebookPanel,
    /// `drgnx-notebook-chip-type`
    NotebookChipType,
    /// `drgnx-notebook-output`
    NotebookOutput,
    /// `drgnx-notebook-error`
    NotebookError,
    /// `drgnx-notebook-stale`
    NotebookStale,
    /// `drgnx-notebook-cut`
    NotebookCut,
    /// `drgnx-notebook-error-row`
    NotebookErrorRow,
    /// `drgnx-notebook-current-row`
    NotebookCurrentRow,
    /// `drgnx-notebook-inverse`
    NotebookInverse,
    /// `drgnx-agent-panel-perm-head`
    AgentPanelPermHead,
    /// `drgnx-agent-panel-lens`
    AgentPanelLens,
    /// `drgnx-agent-panel-lens-on`
    AgentPanelLensOn,
    /// `drgnx-agent-panel-tag`
    AgentPanelTag,
    /// `drgnx-agent-panel-tag-on`
    AgentPanelTagOn,
    /// `drgnx-agent-panel-title`
    AgentPanelTitle,
    /// `drgnx-agent-panel-subtle`
    AgentPanelSubtle,
    /// `drgnx-agent-panel-chip`
    AgentPanelChip,
    /// `drgnx-agent-panel-code`
    AgentPanelCode,
    /// `drgnx-agent-panel-gap`
    AgentPanelGap,
    /// `drgnx-agent-panel-warn`
    AgentPanelWarn,
    /// `drgnx-agent-panel-ok`
    AgentPanelOk,
    /// `drgnx-agent-panel-fail`
    AgentPanelFail,
    /// `drgnx-agent-panel-run`
    AgentPanelRun,
    /// `drgnx-agent-panel-you`
    AgentPanelYou,
    /// `drgnx-agent-panel-md-emph`
    AgentPanelMdEmph,
    /// `drgnx-agent-panel-md-strong`
    AgentPanelMdStrong,
    /// `drgnx-agent-panel-md-strike`
    AgentPanelMdStrike,
    /// `drgnx-agent-panel-md-link`
    AgentPanelMdLink,
    /// `drgnx-agent-panel-md-code`
    AgentPanelMdCode,
    /// `drgnx-agent-panel-md-heading`
    AgentPanelMdHeading,
    /// `drgnx-agent-panel-md-quote`
    AgentPanelMdQuote,
    /// `drgnx-agent-panel-md-rule`
    AgentPanelMdRule,
    /// `drgnx-agent-panel-added`
    AgentPanelAdded,
    /// `drgnx-agent-panel-removed`
    AgentPanelRemoved,
    /// `drgnx-agent-panel-context`
    AgentPanelContext,
    /// `drgnx-agent-panel-output`
    AgentPanelOutput,
    /// `drgnx-agent-settings-heading`
    AgentSettingsHeading,
    /// `drgnx-agent-settings-dim`
    AgentSettingsDim,
    /// `drgnx-agent-settings-ok`
    AgentSettingsOk,
    /// `drgnx-agent-settings-problem`
    AgentSettingsProblem,
    /// `drgnx-agent-settings-warning`
    AgentSettingsWarning,
    /// `drgnx-ai-ghost`
    AiGhost,
    /// `drgnx-plugins-heading`
    PluginsHeading,
    /// `drgnx-plugins-label`
    PluginsLabel,
    /// `drgnx-plugins-warn`
    PluginsWarn,
    /// `drgnx-remote-connected`
    RemoteConnected,
    /// `drgnx-remote-lost`
    RemoteLost,
    /// `drgnx-replace-match`
    ReplaceMatch,
    /// `drgnx-replace-current`
    ReplaceCurrent,
    /// `drgnx-replace-old`
    ReplaceOld,
    /// `drgnx-replace-new`
    ReplaceNew,
    /// `drgnx-replace-dim`
    ReplaceDim,
    /// `drgnx-replace-chip`
    ReplaceChip,
    /// `drgnx-replace-chip-on`
    ReplaceChipOn,
    /// `drgnx-replace-on`
    ReplaceOn,
    /// `drgnx-replace-ctx`
    ReplaceCtx,
    /// `drgnx-replace-kind`
    ReplaceKind,
    /// `drgnx-replace-folder`
    ReplaceFolder,
    /// `drgnx-replace-symbol`
    ReplaceSymbol,
    /// `drgnx-replace-score`
    ReplaceScore,
    /// `drgnx-replace-preview-head`
    ReplacePreviewHead,
    /// `drgnx-replace-preview-def`
    ReplacePreviewDef,
    /// `drgnx-replace-preview-number`
    ReplacePreviewNumber,
    /// `drgnx-replace-preview-del`
    ReplacePreviewDel,
    /// `drgnx-replace-preview-add`
    ReplacePreviewAdd,
    /// `drgnx-replace-preview-word-old`
    ReplacePreviewWordOld,
    /// `drgnx-replace-preview-word-new`
    ReplacePreviewWordNew,
    /// `drgnx-replace-preview-kept`
    ReplacePreviewKept,
    /// `drgnx-replace-preview-group`
    ReplacePreviewGroup,
    /// `drgnx-replace-tick-on`
    ReplaceTickOn,
    /// `drgnx-replace-tick-mark`
    ReplaceTickMark,
    /// `drgnx-replace-tick-off`
    ReplaceTickOff,
    /// `drgnx-replace-sheet-key`
    ReplaceSheetKey,
    /// `drgnx-replace-sheet-code`
    ReplaceSheetCode,
    /// `drgnx-replace-plus`
    ReplacePlus,
    /// `drgnx-replace-minus`
    ReplaceMinus,
    /// `drgnx-replace-sheet-rule`
    ReplaceSheetRule,
    /// `drgnx-replace-sheet-selected`
    ReplaceSheetSelected,
    /// `drgnx-replace-preview-empty`
    ReplacePreviewEmpty,
    /// `drgnx-review-critical`
    ReviewCritical,
    /// `drgnx-review-important`
    ReviewImportant,
    /// `drgnx-review-minor`
    ReviewMinor,
    /// `drgnx-runners-number`
    RunnersNumber,
    /// `drgnx-runners-name`
    RunnersName,
    /// `drgnx-runners-ready`
    RunnersReady,
    /// `drgnx-runners-out`
    RunnersOut,
    /// `drgnx-runners-reason`
    RunnersReason,
    /// `drgnx-runners-header`
    RunnersHeader,
    /// `drgnx-runners-dim`
    RunnersDim,
    /// `drgnx-runners-running`
    RunnersRunning,
    /// `drgnx-runners-attention`
    RunnersAttention,
    /// `drgnx-runners-error`
    RunnersError,
    /// `drgnx-runners-subtle`
    RunnersSubtle,
    /// `drgnx-runners-os`
    RunnersOs,
    /// `drgnx-scm-section`
    ScmSection,
    /// `drgnx-scm-deleted`
    ScmDeleted,
    /// `drgnx-scm-lane`
    ScmLane,
    /// `drgnx-scm-incoming`
    ScmIncoming,
    /// `drgnx-scm-outgoing`
    ScmOutgoing,
    /// `drgnx-scm-ref`
    ScmRef,
    /// `drgnx-search-edit-file`
    SearchEditFile,
    /// `drgnx-search-edit-number`
    SearchEditNumber,
    /// `drgnx-search-edit-context`
    SearchEditContext,
    /// `drgnx-search-edit-edited`
    SearchEditEdited,
    /// `drgnx-search-edit-deleted`
    SearchEditDeleted,
    /// `drgnx-search-edit-conflict`
    SearchEditConflict,
    /// `drgnx-search-edit-held`
    SearchEditHeld,
    /// `drgnx-search-handoff-chip`
    SearchHandoffChip,
    /// `drgnx-search-handoff-title`
    SearchHandoffTitle,
    /// `drgnx-shortcuts-heading`
    ShortcutsHeading,
    /// `drgnx-shortcuts-dim`
    ShortcutsDim,
    /// `drgnx-shortcuts-key`
    ShortcutsKey,
    /// `drgnx-shortcuts-on`
    ShortcutsOn,
    /// `drgnx-shortcuts-conflict`
    ShortcutsConflict,
    /// `drgnx-shortcuts-warning`
    ShortcutsWarning,
    /// `drgnx-term-default`
    TermDefault,
    /// `drgnx-term-selection`
    TermSelection,
    /// `drgnx-term-search`
    TermSearch,
    /// `drgnx-term-search-selected`
    TermSearchSelected,
    /// `drgnx-term-cursor`
    TermCursor,
    /// `drgnx-term-image-alt`
    TermImageAlt,
    /// `drgnx-work-bar`
    WorkBar,
    /// `drgnx-work-bar-rest`
    WorkBarRest,
    /// `drgnx-work-flow-text`
    WorkFlowText,
    /// `drgnx-work-flow-detail-text`
    WorkFlowDetailText,
    /// `drgnx-work-flow-section`
    WorkFlowSection,
    /// `drgnx-work-flow-agent`
    WorkFlowAgent,
    /// `drgnx-work-flow-label`
    WorkFlowLabel,
    /// `drgnx-work-flow-key`
    WorkFlowKey,
    /// `drgnx-work-flow-heading`
    WorkFlowHeading,
    /// `drgnx-work-flow-chip-ok`
    WorkFlowChipOk,
    /// `drgnx-work-flow-chip-run`
    WorkFlowChipRun,
    /// `drgnx-work-flow-chip-held`
    WorkFlowChipHeld,
    /// `drgnx-work-flow-chip-err`
    WorkFlowChipErr,
    /// `drgnx-work-flow-chip-wait`
    WorkFlowChipWait,
    /// `drgnx-work-flow-card`
    WorkFlowCard,
    /// `drgnx-work-flow-card-text`
    WorkFlowCardText,
    /// `drgnx-work-flow-card-label`
    WorkFlowCardLabel,
    /// `drgnx-work-flow-card-heading`
    WorkFlowCardHeading,
    /// `drgnx-work-flow-code`
    WorkFlowCode,
    /// `drgnx-work-flow-card-code`
    WorkFlowCardCode,
    /// `drgnx-work-band`
    WorkBand,
    /// `drgnx-work-dim`
    WorkDim,
    /// `drgnx-work-card`
    WorkCard,
    /// `drgnx-work-pane`
    WorkPane,
    /// `drgnx-work-title`
    WorkTitle,
    /// `drgnx-work-meta`
    WorkMeta,
    /// `drgnx-work-selected`
    WorkSelected,
    /// `drgnx-work-chain`
    WorkChain,
    /// `drgnx-work-overlap`
    WorkOverlap,
    /// `drgnx-work-needs-you`
    WorkNeedsYou,
    /// `drgnx-work-edge`
    WorkEdge,
    /// `drgnx-work-edge-strong`
    WorkEdgeStrong,
    /// `drgnx-work-tail-outline`
    WorkTailOutline,
    /// `drgnx-work-label`
    WorkLabel,
    /// `drgnx-work-lens-title`
    WorkLensTitle,
    /// `drgnx-work-lens-rail`
    WorkLensRail,
    /// `drgnx-work-lens-seg`
    WorkLensSeg,
    /// `drgnx-work-lens-current`
    WorkLensCurrent,
    /// `drgnx-work-lens-key`
    WorkLensKey,
    /// `drgnx-work-chip`
    WorkChip,
    /// `drgnx-work-step-number`
    WorkStepNumber,
    /// `drgnx-work-thought`
    WorkThought,
    /// `drgnx-work-plus`
    WorkPlus,
    /// `drgnx-work-minus`
    WorkMinus,
    /// `drgnx-work-needs-you-key`
    WorkNeedsYouKey,
    /// `drgnx-work-who-1`
    WorkWho1,
    /// `drgnx-work-who-2`
    WorkWho2,
    /// `drgnx-work-who-3`
    WorkWho3,
    /// `drgnx-work-who-4`
    WorkWho4,
    /// `drgnx-work-who-5`
    WorkWho5,
    /// `drgnx-work-who-6`
    WorkWho6,
    /// `drgnx-work-new`
    WorkNew,
    /// `drgnx-work-agent-1`
    WorkAgent1,
    /// `drgnx-work-agent-2`
    WorkAgent2,
    /// `drgnx-work-agent-3`
    WorkAgent3,
    /// `drgnx-work-agent-4`
    WorkAgent4,
    /// `drgnx-work-agent-5`
    WorkAgent5,
    /// `drgnx-work-agent-6`
    WorkAgent6,
    /// `drgnx-work-seg-read`
    WorkSegRead,
    /// `drgnx-work-seg-edit`
    WorkSegEdit,
    /// `drgnx-work-seg-tool`
    WorkSegTool,
    /// `drgnx-work-seg-think`
    WorkSegThink,
    /// `drgnx-work-seg-job`
    WorkSegJob,
    /// `drgnx-work-seg-wait`
    WorkSegWait,
    /// `drgnx-chip`
    Chip,
    /// `drgnx-badge`
    Badge,
    /// `drgnx-kit-chip-accent-solid`
    KitChipAccentSolid,
    /// `drgnx-button`
    Button,
    /// `drgnx-button-hover`
    ButtonHover,
    /// `drgnx-button-pressed`
    ButtonPressed,
    /// `drgnx-focus-ring`
    FocusRing,
    /// `drgnx-card-top`
    CardTop,
    /// `drgnx-card-mid`
    CardMid,
    /// `drgnx-card-bottom`
    CardBottom,
    /// `drgnx-card-single`
    CardSingle,
    /// `drgnx-card-sel-top`
    CardSelTop,
    /// `drgnx-card-sel-mid`
    CardSelMid,
    /// `drgnx-card-sel-bottom`
    CardSelBottom,
    /// `drgnx-card-sel-single`
    CardSelSingle,
    /// `drgnx-inlay-hint`
    InlayHint,
    /// `drgnx-look-bridge-label`
    LookBridgeLabel,
    /// `drgnx-look-bridge-file-modified`
    LookBridgeFileModified,
    /// `drgnx-look-bridge-file-new`
    LookBridgeFileNew,
    /// `drgnx-look-bridge-file-deleted`
    LookBridgeFileDeleted,
    /// `drgnx-quickhelp`
    Quickhelp,
    /// `drgnx-quickhelp-title`
    QuickhelpTitle,
    /// `drgnx-quickhelp-data-tip`
    QuickhelpDataTip,
    /// `drgnx-start-title`
    StartTitle,
    /// `drgnx-start-key`
    StartKey,
    /// `drgnx-start-quiet`
    StartQuiet,
    /// `drgnx-statusbar-waiting`
    StatusbarWaiting,
    /// `drgnx-statusbar`
    Statusbar,
    /// `drgnx-statusbar-hover`
    StatusbarHover,
    /// `drgnx-topline`
    Topline,
    /// `drgnx-topline-hover`
    ToplineHover,
    /// `drgnx-topline-strong`
    ToplineStrong,
    /// `drgnx-kit-row`
    KitRow,
    /// `drgnx-kit-button-primary`
    KitButtonPrimary,
    /// `drgnx-kit-button-secondary`
    KitButtonSecondary,
    /// `drgnx-kit-button-quiet`
    KitButtonQuiet,
    /// `drgnx-kit-button-danger`
    KitButtonDanger,
    /// `drgnx-kit-key-hint-cap`
    KitKeyHintCap,
    /// `drgnx-kit-key-hint-menu`
    KitKeyHintMenu,
    /// `drgnx-kit-agent-mark`
    KitAgentMark,
    /// `drgnx-kit-progress`
    KitProgress,
    /// `drgnx-kit-progress-fill`
    KitProgressFill,
    /// `drgnx-kit-progress-meter-fill`
    KitProgressMeterFill,
    /// `drgnx-kit-progress-meter-near`
    KitProgressMeterNear,
    /// `drgnx-kit-progress-meter-reached`
    KitProgressMeterReached,
    /// `drgnx-kit-progress-meter-tick`
    KitProgressMeterTick,
    /// `drgnx-kit-progress-meter-tick-near`
    KitProgressMeterTickNear,
    /// `drgnx-kit-progress-meter-span`
    KitProgressMeterSpan,
    /// `drgnx-kit-progress-meter-outline`
    KitProgressMeterOutline,
    /// `drgnx-kit-section-header`
    KitSectionHeader,
    /// `drgnx-kit-card-plain-single`
    KitCardPlainSingle,
    /// `drgnx-kit-card-plain-top`
    KitCardPlainTop,
    /// `drgnx-kit-card-plain-mid`
    KitCardPlainMid,
    /// `drgnx-kit-card-plain-bottom`
    KitCardPlainBottom,
    /// `drgnx-kit-card-needs-you-single`
    KitCardNeedsYouSingle,
    /// `drgnx-kit-card-needs-you-top`
    KitCardNeedsYouTop,
    /// `drgnx-kit-card-needs-you-mid`
    KitCardNeedsYouMid,
    /// `drgnx-kit-card-needs-you-bottom`
    KitCardNeedsYouBottom,
    /// `drgnx-kit-card-selected-single`
    KitCardSelectedSingle,
    /// `drgnx-kit-card-selected-top`
    KitCardSelectedTop,
    /// `drgnx-kit-card-selected-mid`
    KitCardSelectedMid,
    /// `drgnx-kit-card-selected-bottom`
    KitCardSelectedBottom,
    /// `drgnx-kit-chip-neutral-soft`
    KitChipNeutralSoft,
    /// `drgnx-kit-chip-accent-soft`
    KitChipAccentSoft,
    /// `drgnx-kit-chip-warn-soft`
    KitChipWarnSoft,
    /// `drgnx-kit-chip-ok-soft`
    KitChipOkSoft,
    /// `drgnx-kit-chip-error-soft`
    KitChipErrorSoft,
    /// `drgnx-kit-chip-neutral-solid`
    KitChipNeutralSolid,
    /// `drgnx-kit-chip-warn-solid`
    KitChipWarnSolid,
    /// `drgnx-kit-chip-ok-solid`
    KitChipOkSolid,
    /// `drgnx-kit-chip-error-solid`
    KitChipErrorSolid,
    /// `drgnx-kit-status-dot-done`
    KitStatusDotDone,
    /// `drgnx-kit-status-dot-running`
    KitStatusDotRunning,
    /// `drgnx-kit-status-dot-needs-you`
    KitStatusDotNeedsYou,
    /// `drgnx-kit-status-dot-idle`
    KitStatusDotIdle,
    /// `drgnx-kit-status-dot-error`
    KitStatusDotError,
    /// `drgnx-kit-range-bar`
    KitRangeBar,
    /// `drgnx-kit-range-bar-forecast`
    KitRangeBarForecast,
    /// `drgnx-kit-range-bar-tail`
    KitRangeBarTail,
    /// `drgnx-kit-range-bar-late`
    KitRangeBarLate,
    /// `drgnx-kit-range-bar-wait`
    KitRangeBarWait,
    /// `drgnx-kit-range-bar-seg-read`
    KitRangeBarSegRead,
    /// `drgnx-kit-range-bar-seg-search`
    KitRangeBarSegSearch,
    /// `drgnx-kit-range-bar-seg-web`
    KitRangeBarSegWeb,
    /// `drgnx-kit-range-bar-seg-think`
    KitRangeBarSegThink,
    /// `drgnx-kit-range-bar-seg-edit`
    KitRangeBarSegEdit,
    /// `drgnx-kit-range-bar-seg-test`
    KitRangeBarSegTest,
    /// `drgnx-kit-range-bar-seg-job`
    KitRangeBarSegJob,
    /// `drgnx-kit-range-bar-seg-wait`
    KitRangeBarSegWait,
    /// `drgnx-kit-time-axis`
    KitTimeAxis,
    /// `drgnx-kit-time-axis-now`
    KitTimeAxisNow,
    /// `drgnx-kit-tab`
    KitTab,
    /// `drgnx-kit-tab-current`
    KitTabCurrent,
    /// `drgnx-kit-tab-current-inactive`
    KitTabCurrentInactive,
    /// `drgnx-kit-tab-panel-current`
    KitTabPanelCurrent,
    /// `drgnx-kit-tab-preview`
    KitTabPreview,
    /// `drgnx-kit-question-card`
    KitQuestionCard,
    /// `drgnx-kit-question-card-head`
    KitQuestionCardHead,
    /// `drgnx-kit-segmented`
    KitSegmented,
    /// `drgnx-kit-segmented-current`
    KitSegmentedCurrent,
    /// `drgnx-kit-diff-block-head`
    KitDiffBlockHead,
    /// `drgnx-kit-diff-block-hunk`
    KitDiffBlockHunk,
    /// `drgnx-kit-diff-block-ctx`
    KitDiffBlockCtx,
    /// `drgnx-kit-diff-block-add`
    KitDiffBlockAdd,
    /// `drgnx-kit-diff-block-del`
    KitDiffBlockDel,
    /// `drgnx-kit-empty-state`
    KitEmptyState,
    /// `drgnx-kit-text-input`
    KitTextInput,
    /// `drgnx-kit-text-input-multi-top`
    KitTextInputMultiTop,
    /// `drgnx-kit-text-input-multi-mid`
    KitTextInputMultiMid,
    /// `drgnx-kit-text-input-multi-bottom`
    KitTextInputMultiBottom,
    /// `drgnx-kit-rail-item`
    KitRailItem,
    /// `drgnx-kit-rail-item-current`
    KitRailItemCurrent,
    /// `drgnx-kit-rail-item-bar`
    KitRailItemBar,
    /// `drgnx-kit-rail-item-dot`
    KitRailItemDot,
    /// `drgnx-kit-toast`
    KitToast,
    /// `drgnx-kit-tooltip`
    KitTooltip,
}

impl FaceId {
    /// Every face, in this file's order.
    pub const ALL: [FaceId; 577] = [
        FaceId::Default,
        FaceId::Bold,
        FaceId::Italic,
        FaceId::Shadow,
        FaceId::Error,
        FaceId::Warning,
        FaceId::Success,
        FaceId::Link,
        FaceId::Highlight,
        FaceId::AgentsHooksRefused,
        FaceId::AgentsHooksNote,
        FaceId::AgentsHooksChanged,
        FaceId::AgentsHooksBusy,
        FaceId::ContextSystem,
        FaceId::ContextTools,
        FaceId::ContextFiles,
        FaceId::ContextToolOutput,
        FaceId::ContextConversation,
        FaceId::ContextFree,
        FaceId::SurfaceGap,
        FaceId::SurfacePanel,
        FaceId::SurfaceRaised,
        FaceId::SurfaceOverlay,
        FaceId::TextMuted,
        FaceId::TextSubtle,
        FaceId::TextDisabled,
        FaceId::Border,
        FaceId::BorderStrong,
        FaceId::BorderSubtle,
        FaceId::Accent,
        FaceId::Hover,
        FaceId::Selected,
        FaceId::SelectedQuiet,
        FaceId::SelectedInactive,
        FaceId::RowSelected,
        FaceId::SelectedSecondary,
        FaceId::Focus,
        FaceId::StatusAttention,
        FaceId::ChipAttention,
        FaceId::TintWarn,
        FaceId::Control,
        FaceId::ControlPrimary,
        FaceId::Pill,
        FaceId::PillOn,
        FaceId::FocusLine,
        FaceId::PillAccent,
        FaceId::PillAgent,
        FaceId::Agent1,
        FaceId::Agent2,
        FaceId::Agent3,
        FaceId::Agent4,
        FaceId::Agent5,
        FaceId::Agent6,
        FaceId::Agent7,
        FaceId::Agent8,
        FaceId::Agent9,
        FaceId::Agent10,
        FaceId::Agent11,
        FaceId::Agent12,
        FaceId::ControlHidden,
        FaceId::HoverRow,
        FaceId::HistoryCompareHeading,
        FaceId::HistoryCompareBy,
        FaceId::HistoryHeading,
        FaceId::HistoryEffect,
        FaceId::HistoryLabel,
        FaceId::MarksAdded,
        FaceId::MarksChanged,
        FaceId::MarksDeleted,
        FaceId::MarksError,
        FaceId::MarksWarning,
        FaceId::MarksInfo,
        FaceId::MarksHit,
        FaceId::MarksBookmark,
        FaceId::MarksSymbol,
        FaceId::MarksAgent,
        FaceId::ModalNormal,
        FaceId::ModalInsert,
        FaceId::ModalVisual,
        FaceId::ModalEmacs,
        FaceId::PaletteFooter,
        FaceId::Keycap,
        FaceId::PaletteGroup,
        FaceId::PaletteMatch,
        FaceId::PaletteAsked,
        FaceId::QuickOpenMatch,
        FaceId::RulerView,
        FaceId::SayLabel,
        FaceId::SayAgent,
        FaceId::SayWarning,
        FaceId::SheetHeading,
        FaceId::TrustRestricted,
        FaceId::UiText,
        FaceId::UiHeading,
        FaceId::UiCaption,
        FaceId::UiTitle,
        FaceId::CodeSmall,
        FaceId::AgentProse,
        FaceId::Terminal,
        FaceId::StatusOk,
        FaceId::StatusInfo,
        FaceId::StatusWarn,
        FaceId::StatusFail,
        FaceId::StatusNeedsYou,
        FaceId::UiButton,
        FaceId::UiButtonPrimary,
        FaceId::UiClose,
        FaceId::BuffersClose,
        FaceId::BuffersModified,
        FaceId::BuffersActive,
        FaceId::ChromeCrumb,
        FaceId::ExplorerRoot,
        FaceId::ExplorerDirectory,
        FaceId::ExplorerFile,
        FaceId::ExplorerGuide,
        FaceId::ExplorerSelected,
        FaceId::GitModified,
        FaceId::GitAdded,
        FaceId::GitDeleted,
        FaceId::GitConflict,
        FaceId::GitIgnored,
        FaceId::GridDrop,
        FaceId::OutlineCurrent,
        FaceId::ViewMatch,
        FaceId::ViewChain,
        FaceId::ViewLit,
        FaceId::ViewStale,
        FaceId::ViewSelected,
        FaceId::TermColor0,
        FaceId::TermColor1,
        FaceId::TermColor2,
        FaceId::TermColor3,
        FaceId::TermColor4,
        FaceId::TermColor5,
        FaceId::TermColor6,
        FaceId::TermColor7,
        FaceId::TermColor8,
        FaceId::TermColor9,
        FaceId::TermColor10,
        FaceId::TermColor11,
        FaceId::TermColor12,
        FaceId::TermColor13,
        FaceId::TermColor14,
        FaceId::TermColor15,
        FaceId::TermFaint,
        FaceId::TermBold,
        FaceId::WbBar,
        FaceId::WbSection,
        FaceId::WbIslandTitle,
        FaceId::WbIslandControl,
        FaceId::FoldSummary,
        FaceId::FoldName,
        FaceId::MinimapPeekHeader,
        FaceId::MinimapLabel,
        FaceId::Sticky,
        FaceId::StickyLine,
        FaceId::MarksPin,
        FaceId::Blame,
        FaceId::DebugBisectGood,
        FaceId::DebugBisectBad,
        FaceId::DebugBisectSkip,
        FaceId::DebugConsoleStderr,
        FaceId::DebugConsoleImportant,
        FaceId::DebugConsoleConsole,
        FaceId::DebugConsoleInput,
        FaceId::DebugConsoleResult,
        FaceId::DebugConsoleLogpoint,
        FaceId::DebugConsoleSource,
        FaceId::DebugConsoleTime,
        FaceId::DebugConsoleCount,
        FaceId::DebugConsoleStale,
        FaceId::DebugConsolePrompt,
        FaceId::DebugConsoleBold,
        FaceId::DebugConsoleFaint,
        FaceId::DebugConsoleItalic,
        FaceId::DebugConsoleUnderline,
        FaceId::DebugDisassemblyAddress,
        FaceId::DebugDisassemblyBytes,
        FaceId::DebugDisassemblySource,
        FaceId::DebugDisassemblyMnemonic,
        FaceId::DebugDisassemblyRegister,
        FaceId::DebugDisassemblySymbol,
        FaceId::DebugDisassemblyPlace,
        FaceId::DebugDisassemblyStep,
        FaceId::DebugForkSame,
        FaceId::DebugForkDiffers,
        FaceId::DebugForkHeading,
        FaceId::DebugBreakpoint,
        FaceId::DebugUnverified,
        FaceId::DebugHover,
        FaceId::DebugStopped,
        FaceId::DebugFrame,
        FaceId::DebugException,
        FaceId::DebugAgentRing,
        FaceId::DebugStoppedLine,
        FaceId::DebugFrameLine,
        FaceId::DebugExceptionLine,
        FaceId::DebugExceptionCard,
        FaceId::DebugExceptionTitle,
        FaceId::DebugExceptionHint,
        FaceId::DebugBreakpointInline,
        FaceId::DebugRulerBreakpoint,
        FaceId::DebugRulerUnverified,
        FaceId::DebugRulerStop,
        FaceId::DebugBreakpointCandidate,
        FaceId::DebugInlineValue,
        FaceId::DebugInlineValueChanged,
        FaceId::DebugHeapCard,
        FaceId::DebugHeapTitle,
        FaceId::DebugHeapType,
        FaceId::DebugHeapName,
        FaceId::DebugHeapValue,
        FaceId::DebugHeapString,
        FaceId::DebugHeapReference,
        FaceId::DebugHeapCut,
        FaceId::DebugHeapChanged,
        FaceId::DebugHeapGone,
        FaceId::DebugHypothesisOpen,
        FaceId::DebugHypothesisConfirmed,
        FaceId::DebugHypothesisRejected,
        FaceId::DebugMemoryAddress,
        FaceId::DebugMemoryUnreadable,
        FaceId::DebugMemoryCursor,
        FaceId::DebugShareWarning,
        FaceId::DebugShareWarningIcon,
        FaceId::DebugShareCode,
        FaceId::DebugShareCodeEdge,
        FaceId::DebugShareLabel,
        FaceId::DebugSharePath,
        FaceId::DebugShareNote,
        FaceId::DebugProbe,
        FaceId::DebugProbeValues,
        FaceId::DebugTimelineHead,
        FaceId::DebugTimelineDim,
        FaceId::DebugTimelineStep,
        FaceId::DebugTimelineCurrent,
        FaceId::DebugPastBanner,
        FaceId::DebugPastLine,
        FaceId::DebugNotWhatRan,
        FaceId::DebugViewSection,
        FaceId::DebugViewScope,
        FaceId::DebugViewName,
        FaceId::DebugViewValue,
        FaceId::DebugViewString,
        FaceId::DebugViewNumber,
        FaceId::DebugViewType,
        FaceId::DebugViewChanged,
        FaceId::DebugViewError,
        FaceId::DebugViewLink,
        FaceId::DebugViewChip,
        FaceId::DebugViewChipQuiet,
        FaceId::DebugViewPlace,
        FaceId::DebugViewCondition,
        FaceId::DebugViewCurrent,
        FaceId::DebugViewTick,
        FaceId::DebugViewBreakpoint,
        FaceId::DebugViewBreakpointOff,
        FaceId::DebugViewGuide,
        FaceId::DebugViewDim,
        FaceId::DebugViewStart,
        FaceId::DebugViewPicker,
        FaceId::DebugTipName,
        FaceId::DebugTipNumber,
        FaceId::DebugTipString,
        FaceId::DebugTipValue,
        FaceId::DebugTipType,
        FaceId::HunkAdded,
        FaceId::HunkChanged,
        FaceId::HunkDeleted,
        FaceId::NotebookCell,
        FaceId::NotebookCellSelected,
        FaceId::NotebookHead,
        FaceId::NotebookPrompt,
        FaceId::NotebookRunButton,
        FaceId::NotebookTool,
        FaceId::NotebookChip,
        FaceId::NotebookPanel,
        FaceId::NotebookChipType,
        FaceId::NotebookOutput,
        FaceId::NotebookError,
        FaceId::NotebookStale,
        FaceId::NotebookCut,
        FaceId::NotebookErrorRow,
        FaceId::NotebookCurrentRow,
        FaceId::NotebookInverse,
        FaceId::AgentPanelPermHead,
        FaceId::AgentPanelLens,
        FaceId::AgentPanelLensOn,
        FaceId::AgentPanelTag,
        FaceId::AgentPanelTagOn,
        FaceId::AgentPanelTitle,
        FaceId::AgentPanelSubtle,
        FaceId::AgentPanelChip,
        FaceId::AgentPanelCode,
        FaceId::AgentPanelGap,
        FaceId::AgentPanelWarn,
        FaceId::AgentPanelOk,
        FaceId::AgentPanelFail,
        FaceId::AgentPanelRun,
        FaceId::AgentPanelYou,
        FaceId::AgentPanelMdEmph,
        FaceId::AgentPanelMdStrong,
        FaceId::AgentPanelMdStrike,
        FaceId::AgentPanelMdLink,
        FaceId::AgentPanelMdCode,
        FaceId::AgentPanelMdHeading,
        FaceId::AgentPanelMdQuote,
        FaceId::AgentPanelMdRule,
        FaceId::AgentPanelAdded,
        FaceId::AgentPanelRemoved,
        FaceId::AgentPanelContext,
        FaceId::AgentPanelOutput,
        FaceId::AgentSettingsHeading,
        FaceId::AgentSettingsDim,
        FaceId::AgentSettingsOk,
        FaceId::AgentSettingsProblem,
        FaceId::AgentSettingsWarning,
        FaceId::AiGhost,
        FaceId::PluginsHeading,
        FaceId::PluginsLabel,
        FaceId::PluginsWarn,
        FaceId::RemoteConnected,
        FaceId::RemoteLost,
        FaceId::ReplaceMatch,
        FaceId::ReplaceCurrent,
        FaceId::ReplaceOld,
        FaceId::ReplaceNew,
        FaceId::ReplaceDim,
        FaceId::ReplaceChip,
        FaceId::ReplaceChipOn,
        FaceId::ReplaceOn,
        FaceId::ReplaceCtx,
        FaceId::ReplaceKind,
        FaceId::ReplaceFolder,
        FaceId::ReplaceSymbol,
        FaceId::ReplaceScore,
        FaceId::ReplacePreviewHead,
        FaceId::ReplacePreviewDef,
        FaceId::ReplacePreviewNumber,
        FaceId::ReplacePreviewDel,
        FaceId::ReplacePreviewAdd,
        FaceId::ReplacePreviewWordOld,
        FaceId::ReplacePreviewWordNew,
        FaceId::ReplacePreviewKept,
        FaceId::ReplacePreviewGroup,
        FaceId::ReplaceTickOn,
        FaceId::ReplaceTickMark,
        FaceId::ReplaceTickOff,
        FaceId::ReplaceSheetKey,
        FaceId::ReplaceSheetCode,
        FaceId::ReplacePlus,
        FaceId::ReplaceMinus,
        FaceId::ReplaceSheetRule,
        FaceId::ReplaceSheetSelected,
        FaceId::ReplacePreviewEmpty,
        FaceId::ReviewCritical,
        FaceId::ReviewImportant,
        FaceId::ReviewMinor,
        FaceId::RunnersNumber,
        FaceId::RunnersName,
        FaceId::RunnersReady,
        FaceId::RunnersOut,
        FaceId::RunnersReason,
        FaceId::RunnersHeader,
        FaceId::RunnersDim,
        FaceId::RunnersRunning,
        FaceId::RunnersAttention,
        FaceId::RunnersError,
        FaceId::RunnersSubtle,
        FaceId::RunnersOs,
        FaceId::ScmSection,
        FaceId::ScmDeleted,
        FaceId::ScmLane,
        FaceId::ScmIncoming,
        FaceId::ScmOutgoing,
        FaceId::ScmRef,
        FaceId::SearchEditFile,
        FaceId::SearchEditNumber,
        FaceId::SearchEditContext,
        FaceId::SearchEditEdited,
        FaceId::SearchEditDeleted,
        FaceId::SearchEditConflict,
        FaceId::SearchEditHeld,
        FaceId::SearchHandoffChip,
        FaceId::SearchHandoffTitle,
        FaceId::ShortcutsHeading,
        FaceId::ShortcutsDim,
        FaceId::ShortcutsKey,
        FaceId::ShortcutsOn,
        FaceId::ShortcutsConflict,
        FaceId::ShortcutsWarning,
        FaceId::TermDefault,
        FaceId::TermSelection,
        FaceId::TermSearch,
        FaceId::TermSearchSelected,
        FaceId::TermCursor,
        FaceId::TermImageAlt,
        FaceId::WorkBar,
        FaceId::WorkBarRest,
        FaceId::WorkFlowText,
        FaceId::WorkFlowDetailText,
        FaceId::WorkFlowSection,
        FaceId::WorkFlowAgent,
        FaceId::WorkFlowLabel,
        FaceId::WorkFlowKey,
        FaceId::WorkFlowHeading,
        FaceId::WorkFlowChipOk,
        FaceId::WorkFlowChipRun,
        FaceId::WorkFlowChipHeld,
        FaceId::WorkFlowChipErr,
        FaceId::WorkFlowChipWait,
        FaceId::WorkFlowCard,
        FaceId::WorkFlowCardText,
        FaceId::WorkFlowCardLabel,
        FaceId::WorkFlowCardHeading,
        FaceId::WorkFlowCode,
        FaceId::WorkFlowCardCode,
        FaceId::WorkBand,
        FaceId::WorkDim,
        FaceId::WorkCard,
        FaceId::WorkPane,
        FaceId::WorkTitle,
        FaceId::WorkMeta,
        FaceId::WorkSelected,
        FaceId::WorkChain,
        FaceId::WorkOverlap,
        FaceId::WorkNeedsYou,
        FaceId::WorkEdge,
        FaceId::WorkEdgeStrong,
        FaceId::WorkTailOutline,
        FaceId::WorkLabel,
        FaceId::WorkLensTitle,
        FaceId::WorkLensRail,
        FaceId::WorkLensSeg,
        FaceId::WorkLensCurrent,
        FaceId::WorkLensKey,
        FaceId::WorkChip,
        FaceId::WorkStepNumber,
        FaceId::WorkThought,
        FaceId::WorkPlus,
        FaceId::WorkMinus,
        FaceId::WorkNeedsYouKey,
        FaceId::WorkWho1,
        FaceId::WorkWho2,
        FaceId::WorkWho3,
        FaceId::WorkWho4,
        FaceId::WorkWho5,
        FaceId::WorkWho6,
        FaceId::WorkNew,
        FaceId::WorkAgent1,
        FaceId::WorkAgent2,
        FaceId::WorkAgent3,
        FaceId::WorkAgent4,
        FaceId::WorkAgent5,
        FaceId::WorkAgent6,
        FaceId::WorkSegRead,
        FaceId::WorkSegEdit,
        FaceId::WorkSegTool,
        FaceId::WorkSegThink,
        FaceId::WorkSegJob,
        FaceId::WorkSegWait,
        FaceId::Chip,
        FaceId::Badge,
        FaceId::KitChipAccentSolid,
        FaceId::Button,
        FaceId::ButtonHover,
        FaceId::ButtonPressed,
        FaceId::FocusRing,
        FaceId::CardTop,
        FaceId::CardMid,
        FaceId::CardBottom,
        FaceId::CardSingle,
        FaceId::CardSelTop,
        FaceId::CardSelMid,
        FaceId::CardSelBottom,
        FaceId::CardSelSingle,
        FaceId::InlayHint,
        FaceId::LookBridgeLabel,
        FaceId::LookBridgeFileModified,
        FaceId::LookBridgeFileNew,
        FaceId::LookBridgeFileDeleted,
        FaceId::Quickhelp,
        FaceId::QuickhelpTitle,
        FaceId::QuickhelpDataTip,
        FaceId::StartTitle,
        FaceId::StartKey,
        FaceId::StartQuiet,
        FaceId::StatusbarWaiting,
        FaceId::Statusbar,
        FaceId::StatusbarHover,
        FaceId::Topline,
        FaceId::ToplineHover,
        FaceId::ToplineStrong,
        FaceId::KitRow,
        FaceId::KitButtonPrimary,
        FaceId::KitButtonSecondary,
        FaceId::KitButtonQuiet,
        FaceId::KitButtonDanger,
        FaceId::KitKeyHintCap,
        FaceId::KitKeyHintMenu,
        FaceId::KitAgentMark,
        FaceId::KitProgress,
        FaceId::KitProgressFill,
        FaceId::KitProgressMeterFill,
        FaceId::KitProgressMeterNear,
        FaceId::KitProgressMeterReached,
        FaceId::KitProgressMeterTick,
        FaceId::KitProgressMeterTickNear,
        FaceId::KitProgressMeterSpan,
        FaceId::KitProgressMeterOutline,
        FaceId::KitSectionHeader,
        FaceId::KitCardPlainSingle,
        FaceId::KitCardPlainTop,
        FaceId::KitCardPlainMid,
        FaceId::KitCardPlainBottom,
        FaceId::KitCardNeedsYouSingle,
        FaceId::KitCardNeedsYouTop,
        FaceId::KitCardNeedsYouMid,
        FaceId::KitCardNeedsYouBottom,
        FaceId::KitCardSelectedSingle,
        FaceId::KitCardSelectedTop,
        FaceId::KitCardSelectedMid,
        FaceId::KitCardSelectedBottom,
        FaceId::KitChipNeutralSoft,
        FaceId::KitChipAccentSoft,
        FaceId::KitChipWarnSoft,
        FaceId::KitChipOkSoft,
        FaceId::KitChipErrorSoft,
        FaceId::KitChipNeutralSolid,
        FaceId::KitChipWarnSolid,
        FaceId::KitChipOkSolid,
        FaceId::KitChipErrorSolid,
        FaceId::KitStatusDotDone,
        FaceId::KitStatusDotRunning,
        FaceId::KitStatusDotNeedsYou,
        FaceId::KitStatusDotIdle,
        FaceId::KitStatusDotError,
        FaceId::KitRangeBar,
        FaceId::KitRangeBarForecast,
        FaceId::KitRangeBarTail,
        FaceId::KitRangeBarLate,
        FaceId::KitRangeBarWait,
        FaceId::KitRangeBarSegRead,
        FaceId::KitRangeBarSegSearch,
        FaceId::KitRangeBarSegWeb,
        FaceId::KitRangeBarSegThink,
        FaceId::KitRangeBarSegEdit,
        FaceId::KitRangeBarSegTest,
        FaceId::KitRangeBarSegJob,
        FaceId::KitRangeBarSegWait,
        FaceId::KitTimeAxis,
        FaceId::KitTimeAxisNow,
        FaceId::KitTab,
        FaceId::KitTabCurrent,
        FaceId::KitTabCurrentInactive,
        FaceId::KitTabPanelCurrent,
        FaceId::KitTabPreview,
        FaceId::KitQuestionCard,
        FaceId::KitQuestionCardHead,
        FaceId::KitSegmented,
        FaceId::KitSegmentedCurrent,
        FaceId::KitDiffBlockHead,
        FaceId::KitDiffBlockHunk,
        FaceId::KitDiffBlockCtx,
        FaceId::KitDiffBlockAdd,
        FaceId::KitDiffBlockDel,
        FaceId::KitEmptyState,
        FaceId::KitTextInput,
        FaceId::KitTextInputMultiTop,
        FaceId::KitTextInputMultiMid,
        FaceId::KitTextInputMultiBottom,
        FaceId::KitRailItem,
        FaceId::KitRailItemCurrent,
        FaceId::KitRailItemBar,
        FaceId::KitRailItemDot,
        FaceId::KitToast,
        FaceId::KitTooltip,
    ];

    /// The face's name in the host.
    pub const fn name(self) -> &'static str {
        match self {
            FaceId::Default => "default",
            FaceId::Bold => "bold",
            FaceId::Italic => "italic",
            FaceId::Shadow => "shadow",
            FaceId::Error => "error",
            FaceId::Warning => "warning",
            FaceId::Success => "success",
            FaceId::Link => "link",
            FaceId::Highlight => "highlight",
            FaceId::AgentsHooksRefused => "drgnx-agents-hooks-refused",
            FaceId::AgentsHooksNote => "drgnx-agents-hooks-note",
            FaceId::AgentsHooksChanged => "drgnx-agents-hooks-changed",
            FaceId::AgentsHooksBusy => "drgnx-agents-hooks-busy",
            FaceId::ContextSystem => "drgnx-context-system",
            FaceId::ContextTools => "drgnx-context-tools",
            FaceId::ContextFiles => "drgnx-context-files",
            FaceId::ContextToolOutput => "drgnx-context-tool-output",
            FaceId::ContextConversation => "drgnx-context-conversation",
            FaceId::ContextFree => "drgnx-context-free",
            FaceId::SurfaceGap => "drgnx-surface-gap",
            FaceId::SurfacePanel => "drgnx-surface-panel",
            FaceId::SurfaceRaised => "drgnx-surface-raised",
            FaceId::SurfaceOverlay => "drgnx-surface-overlay",
            FaceId::TextMuted => "drgnx-text-muted",
            FaceId::TextSubtle => "drgnx-text-subtle",
            FaceId::TextDisabled => "drgnx-text-disabled",
            FaceId::Border => "drgnx-border",
            FaceId::BorderStrong => "drgnx-border-strong",
            FaceId::BorderSubtle => "drgnx-border-subtle",
            FaceId::Accent => "drgnx-accent",
            FaceId::Hover => "drgnx-hover",
            FaceId::Selected => "drgnx-selected",
            FaceId::SelectedQuiet => "drgnx-selected-quiet",
            FaceId::SelectedInactive => "drgnx-selected-inactive",
            FaceId::RowSelected => "drgnx-row-selected",
            FaceId::SelectedSecondary => "drgnx-selected-secondary",
            FaceId::Focus => "drgnx-focus",
            FaceId::StatusAttention => "drgnx-status-attention",
            FaceId::ChipAttention => "drgnx-chip-attention",
            FaceId::TintWarn => "drgnx-tint-warn",
            FaceId::Control => "drgnx-control",
            FaceId::ControlPrimary => "drgnx-control-primary",
            FaceId::Pill => "drgnx-pill",
            FaceId::PillOn => "drgnx-pill-on",
            FaceId::FocusLine => "drgnx-focus-line",
            FaceId::PillAccent => "drgnx-pill-accent",
            FaceId::PillAgent => "drgnx-pill-agent",
            FaceId::Agent1 => "drgnx-agent-1",
            FaceId::Agent2 => "drgnx-agent-2",
            FaceId::Agent3 => "drgnx-agent-3",
            FaceId::Agent4 => "drgnx-agent-4",
            FaceId::Agent5 => "drgnx-agent-5",
            FaceId::Agent6 => "drgnx-agent-6",
            FaceId::Agent7 => "drgnx-agent-7",
            FaceId::Agent8 => "drgnx-agent-8",
            FaceId::Agent9 => "drgnx-agent-9",
            FaceId::Agent10 => "drgnx-agent-10",
            FaceId::Agent11 => "drgnx-agent-11",
            FaceId::Agent12 => "drgnx-agent-12",
            FaceId::ControlHidden => "drgnx-control-hidden",
            FaceId::HoverRow => "drgnx-hover-row",
            FaceId::HistoryCompareHeading => "drgnx-history-compare-heading",
            FaceId::HistoryCompareBy => "drgnx-history-compare-by",
            FaceId::HistoryHeading => "drgnx-history-heading",
            FaceId::HistoryEffect => "drgnx-history-effect",
            FaceId::HistoryLabel => "drgnx-history-label",
            FaceId::MarksAdded => "drgnx-marks-added",
            FaceId::MarksChanged => "drgnx-marks-changed",
            FaceId::MarksDeleted => "drgnx-marks-deleted",
            FaceId::MarksError => "drgnx-marks-error",
            FaceId::MarksWarning => "drgnx-marks-warning",
            FaceId::MarksInfo => "drgnx-marks-info",
            FaceId::MarksHit => "drgnx-marks-hit",
            FaceId::MarksBookmark => "drgnx-marks-bookmark",
            FaceId::MarksSymbol => "drgnx-marks-symbol",
            FaceId::MarksAgent => "drgnx-marks-agent",
            FaceId::ModalNormal => "drgnx-modal-normal",
            FaceId::ModalInsert => "drgnx-modal-insert",
            FaceId::ModalVisual => "drgnx-modal-visual",
            FaceId::ModalEmacs => "drgnx-modal-emacs",
            FaceId::PaletteFooter => "drgnx-palette-footer",
            FaceId::Keycap => "drgnx-keycap",
            FaceId::PaletteGroup => "drgnx-palette-group",
            FaceId::PaletteMatch => "drgnx-palette-match",
            FaceId::PaletteAsked => "drgnx-palette-asked",
            FaceId::QuickOpenMatch => "drgnx-quick-open-match",
            FaceId::RulerView => "drgnx-ruler-view",
            FaceId::SayLabel => "drgnx-say-label",
            FaceId::SayAgent => "drgnx-say-agent",
            FaceId::SayWarning => "drgnx-say-warning",
            FaceId::SheetHeading => "drgnx-sheet-heading",
            FaceId::TrustRestricted => "drgnx-trust-restricted",
            FaceId::UiText => "drgnx-ui-text",
            FaceId::UiHeading => "drgnx-ui-heading",
            FaceId::UiCaption => "drgnx-ui-caption",
            FaceId::UiTitle => "drgnx-ui-title",
            FaceId::CodeSmall => "drgnx-code-small",
            FaceId::AgentProse => "drgnx-agent-prose",
            FaceId::Terminal => "drgnx-terminal",
            FaceId::StatusOk => "drgnx-status-ok",
            FaceId::StatusInfo => "drgnx-status-info",
            FaceId::StatusWarn => "drgnx-status-warn",
            FaceId::StatusFail => "drgnx-status-fail",
            FaceId::StatusNeedsYou => "drgnx-status-needs-you",
            FaceId::UiButton => "drgnx-ui-button",
            FaceId::UiButtonPrimary => "drgnx-ui-button-primary",
            FaceId::UiClose => "drgnx-ui-close",
            FaceId::BuffersClose => "drgnx-buffers-close",
            FaceId::BuffersModified => "drgnx-buffers-modified",
            FaceId::BuffersActive => "drgnx-buffers-active",
            FaceId::ChromeCrumb => "drgnx-chrome-crumb",
            FaceId::ExplorerRoot => "drgnx-explorer-root",
            FaceId::ExplorerDirectory => "drgnx-explorer-directory",
            FaceId::ExplorerFile => "drgnx-explorer-file",
            FaceId::ExplorerGuide => "drgnx-explorer-guide",
            FaceId::ExplorerSelected => "drgnx-explorer-selected",
            FaceId::GitModified => "drgnx-git-modified",
            FaceId::GitAdded => "drgnx-git-added",
            FaceId::GitDeleted => "drgnx-git-deleted",
            FaceId::GitConflict => "drgnx-git-conflict",
            FaceId::GitIgnored => "drgnx-git-ignored",
            FaceId::GridDrop => "drgnx-grid-drop",
            FaceId::OutlineCurrent => "drgnx-outline-current",
            FaceId::ViewMatch => "drgnx-view-match",
            FaceId::ViewChain => "drgnx-view-chain",
            FaceId::ViewLit => "drgnx-view-lit",
            FaceId::ViewStale => "drgnx-view-stale",
            FaceId::ViewSelected => "drgnx-view-selected",
            FaceId::TermColor0 => "drgnx-term-color-0",
            FaceId::TermColor1 => "drgnx-term-color-1",
            FaceId::TermColor2 => "drgnx-term-color-2",
            FaceId::TermColor3 => "drgnx-term-color-3",
            FaceId::TermColor4 => "drgnx-term-color-4",
            FaceId::TermColor5 => "drgnx-term-color-5",
            FaceId::TermColor6 => "drgnx-term-color-6",
            FaceId::TermColor7 => "drgnx-term-color-7",
            FaceId::TermColor8 => "drgnx-term-color-8",
            FaceId::TermColor9 => "drgnx-term-color-9",
            FaceId::TermColor10 => "drgnx-term-color-10",
            FaceId::TermColor11 => "drgnx-term-color-11",
            FaceId::TermColor12 => "drgnx-term-color-12",
            FaceId::TermColor13 => "drgnx-term-color-13",
            FaceId::TermColor14 => "drgnx-term-color-14",
            FaceId::TermColor15 => "drgnx-term-color-15",
            FaceId::TermFaint => "drgnx-term-faint",
            FaceId::TermBold => "drgnx-term-bold",
            FaceId::WbBar => "drgnx-wb-bar",
            FaceId::WbSection => "drgnx-wb-section",
            FaceId::WbIslandTitle => "drgnx-wb-island-title",
            FaceId::WbIslandControl => "drgnx-wb-island-control",
            FaceId::FoldSummary => "drgnx-fold-summary",
            FaceId::FoldName => "drgnx-fold-name",
            FaceId::MinimapPeekHeader => "drgnx-minimap-peek-header",
            FaceId::MinimapLabel => "drgnx-minimap-label",
            FaceId::Sticky => "drgnx-sticky",
            FaceId::StickyLine => "drgnx-sticky-line",
            FaceId::MarksPin => "drgnx-marks-pin",
            FaceId::Blame => "drgnx-blame",
            FaceId::DebugBisectGood => "drgnx-debug-bisect-good",
            FaceId::DebugBisectBad => "drgnx-debug-bisect-bad",
            FaceId::DebugBisectSkip => "drgnx-debug-bisect-skip",
            FaceId::DebugConsoleStderr => "drgnx-debug-console-stderr",
            FaceId::DebugConsoleImportant => "drgnx-debug-console-important",
            FaceId::DebugConsoleConsole => "drgnx-debug-console-console",
            FaceId::DebugConsoleInput => "drgnx-debug-console-input",
            FaceId::DebugConsoleResult => "drgnx-debug-console-result",
            FaceId::DebugConsoleLogpoint => "drgnx-debug-console-logpoint",
            FaceId::DebugConsoleSource => "drgnx-debug-console-source",
            FaceId::DebugConsoleTime => "drgnx-debug-console-time",
            FaceId::DebugConsoleCount => "drgnx-debug-console-count",
            FaceId::DebugConsoleStale => "drgnx-debug-console-stale",
            FaceId::DebugConsolePrompt => "drgnx-debug-console-prompt",
            FaceId::DebugConsoleBold => "drgnx-debug-console-bold",
            FaceId::DebugConsoleFaint => "drgnx-debug-console-faint",
            FaceId::DebugConsoleItalic => "drgnx-debug-console-italic",
            FaceId::DebugConsoleUnderline => "drgnx-debug-console-underline",
            FaceId::DebugDisassemblyAddress => "drgnx-debug-disassembly-address",
            FaceId::DebugDisassemblyBytes => "drgnx-debug-disassembly-bytes",
            FaceId::DebugDisassemblySource => "drgnx-debug-disassembly-source",
            FaceId::DebugDisassemblyMnemonic => "drgnx-debug-disassembly-mnemonic",
            FaceId::DebugDisassemblyRegister => "drgnx-debug-disassembly-register",
            FaceId::DebugDisassemblySymbol => "drgnx-debug-disassembly-symbol",
            FaceId::DebugDisassemblyPlace => "drgnx-debug-disassembly-place",
            FaceId::DebugDisassemblyStep => "drgnx-debug-disassembly-step",
            FaceId::DebugForkSame => "drgnx-debug-fork-same",
            FaceId::DebugForkDiffers => "drgnx-debug-fork-differs",
            FaceId::DebugForkHeading => "drgnx-debug-fork-heading",
            FaceId::DebugBreakpoint => "drgnx-debug-breakpoint",
            FaceId::DebugUnverified => "drgnx-debug-unverified",
            FaceId::DebugHover => "drgnx-debug-hover",
            FaceId::DebugStopped => "drgnx-debug-stopped",
            FaceId::DebugFrame => "drgnx-debug-frame",
            FaceId::DebugException => "drgnx-debug-exception",
            FaceId::DebugAgentRing => "drgnx-debug-agent-ring",
            FaceId::DebugStoppedLine => "drgnx-debug-stopped-line",
            FaceId::DebugFrameLine => "drgnx-debug-frame-line",
            FaceId::DebugExceptionLine => "drgnx-debug-exception-line",
            FaceId::DebugExceptionCard => "drgnx-debug-exception-card",
            FaceId::DebugExceptionTitle => "drgnx-debug-exception-title",
            FaceId::DebugExceptionHint => "drgnx-debug-exception-hint",
            FaceId::DebugBreakpointInline => "drgnx-debug-breakpoint-inline",
            FaceId::DebugRulerBreakpoint => "drgnx-debug-ruler-breakpoint",
            FaceId::DebugRulerUnverified => "drgnx-debug-ruler-unverified",
            FaceId::DebugRulerStop => "drgnx-debug-ruler-stop",
            FaceId::DebugBreakpointCandidate => "drgnx-debug-breakpoint-candidate",
            FaceId::DebugInlineValue => "drgnx-debug-inline-value",
            FaceId::DebugInlineValueChanged => "drgnx-debug-inline-value-changed",
            FaceId::DebugHeapCard => "drgnx-debug-heap-card",
            FaceId::DebugHeapTitle => "drgnx-debug-heap-title",
            FaceId::DebugHeapType => "drgnx-debug-heap-type",
            FaceId::DebugHeapName => "drgnx-debug-heap-name",
            FaceId::DebugHeapValue => "drgnx-debug-heap-value",
            FaceId::DebugHeapString => "drgnx-debug-heap-string",
            FaceId::DebugHeapReference => "drgnx-debug-heap-reference",
            FaceId::DebugHeapCut => "drgnx-debug-heap-cut",
            FaceId::DebugHeapChanged => "drgnx-debug-heap-changed",
            FaceId::DebugHeapGone => "drgnx-debug-heap-gone",
            FaceId::DebugHypothesisOpen => "drgnx-debug-hypothesis-open",
            FaceId::DebugHypothesisConfirmed => "drgnx-debug-hypothesis-confirmed",
            FaceId::DebugHypothesisRejected => "drgnx-debug-hypothesis-rejected",
            FaceId::DebugMemoryAddress => "drgnx-debug-memory-address",
            FaceId::DebugMemoryUnreadable => "drgnx-debug-memory-unreadable",
            FaceId::DebugMemoryCursor => "drgnx-debug-memory-cursor",
            FaceId::DebugShareWarning => "drgnx-debug-share-warning",
            FaceId::DebugShareWarningIcon => "drgnx-debug-share-warning-icon",
            FaceId::DebugShareCode => "drgnx-debug-share-code",
            FaceId::DebugShareCodeEdge => "drgnx-debug-share-code-edge",
            FaceId::DebugShareLabel => "drgnx-debug-share-label",
            FaceId::DebugSharePath => "drgnx-debug-share-path",
            FaceId::DebugShareNote => "drgnx-debug-share-note",
            FaceId::DebugProbe => "drgnx-debug-probe",
            FaceId::DebugProbeValues => "drgnx-debug-probe-values",
            FaceId::DebugTimelineHead => "drgnx-debug-timeline-head",
            FaceId::DebugTimelineDim => "drgnx-debug-timeline-dim",
            FaceId::DebugTimelineStep => "drgnx-debug-timeline-step",
            FaceId::DebugTimelineCurrent => "drgnx-debug-timeline-current",
            FaceId::DebugPastBanner => "drgnx-debug-past-banner",
            FaceId::DebugPastLine => "drgnx-debug-past-line",
            FaceId::DebugNotWhatRan => "drgnx-debug-not-what-ran",
            FaceId::DebugViewSection => "drgnx-debug-view-section",
            FaceId::DebugViewScope => "drgnx-debug-view-scope",
            FaceId::DebugViewName => "drgnx-debug-view-name",
            FaceId::DebugViewValue => "drgnx-debug-view-value",
            FaceId::DebugViewString => "drgnx-debug-view-string",
            FaceId::DebugViewNumber => "drgnx-debug-view-number",
            FaceId::DebugViewType => "drgnx-debug-view-type",
            FaceId::DebugViewChanged => "drgnx-debug-view-changed",
            FaceId::DebugViewError => "drgnx-debug-view-error",
            FaceId::DebugViewLink => "drgnx-debug-view-link",
            FaceId::DebugViewChip => "drgnx-debug-view-chip",
            FaceId::DebugViewChipQuiet => "drgnx-debug-view-chip-quiet",
            FaceId::DebugViewPlace => "drgnx-debug-view-place",
            FaceId::DebugViewCondition => "drgnx-debug-view-condition",
            FaceId::DebugViewCurrent => "drgnx-debug-view-current",
            FaceId::DebugViewTick => "drgnx-debug-view-tick",
            FaceId::DebugViewBreakpoint => "drgnx-debug-view-breakpoint",
            FaceId::DebugViewBreakpointOff => "drgnx-debug-view-breakpoint-off",
            FaceId::DebugViewGuide => "drgnx-debug-view-guide",
            FaceId::DebugViewDim => "drgnx-debug-view-dim",
            FaceId::DebugViewStart => "drgnx-debug-view-start",
            FaceId::DebugViewPicker => "drgnx-debug-view-picker",
            FaceId::DebugTipName => "drgnx-debug-tip-name",
            FaceId::DebugTipNumber => "drgnx-debug-tip-number",
            FaceId::DebugTipString => "drgnx-debug-tip-string",
            FaceId::DebugTipValue => "drgnx-debug-tip-value",
            FaceId::DebugTipType => "drgnx-debug-tip-type",
            FaceId::HunkAdded => "drgnx-hunk-added",
            FaceId::HunkChanged => "drgnx-hunk-changed",
            FaceId::HunkDeleted => "drgnx-hunk-deleted",
            FaceId::NotebookCell => "drgnx-notebook-cell",
            FaceId::NotebookCellSelected => "drgnx-notebook-cell-selected",
            FaceId::NotebookHead => "drgnx-notebook-head",
            FaceId::NotebookPrompt => "drgnx-notebook-prompt",
            FaceId::NotebookRunButton => "drgnx-notebook-run-button",
            FaceId::NotebookTool => "drgnx-notebook-tool",
            FaceId::NotebookChip => "drgnx-notebook-chip",
            FaceId::NotebookPanel => "drgnx-notebook-panel",
            FaceId::NotebookChipType => "drgnx-notebook-chip-type",
            FaceId::NotebookOutput => "drgnx-notebook-output",
            FaceId::NotebookError => "drgnx-notebook-error",
            FaceId::NotebookStale => "drgnx-notebook-stale",
            FaceId::NotebookCut => "drgnx-notebook-cut",
            FaceId::NotebookErrorRow => "drgnx-notebook-error-row",
            FaceId::NotebookCurrentRow => "drgnx-notebook-current-row",
            FaceId::NotebookInverse => "drgnx-notebook-inverse",
            FaceId::AgentPanelPermHead => "drgnx-agent-panel-perm-head",
            FaceId::AgentPanelLens => "drgnx-agent-panel-lens",
            FaceId::AgentPanelLensOn => "drgnx-agent-panel-lens-on",
            FaceId::AgentPanelTag => "drgnx-agent-panel-tag",
            FaceId::AgentPanelTagOn => "drgnx-agent-panel-tag-on",
            FaceId::AgentPanelTitle => "drgnx-agent-panel-title",
            FaceId::AgentPanelSubtle => "drgnx-agent-panel-subtle",
            FaceId::AgentPanelChip => "drgnx-agent-panel-chip",
            FaceId::AgentPanelCode => "drgnx-agent-panel-code",
            FaceId::AgentPanelGap => "drgnx-agent-panel-gap",
            FaceId::AgentPanelWarn => "drgnx-agent-panel-warn",
            FaceId::AgentPanelOk => "drgnx-agent-panel-ok",
            FaceId::AgentPanelFail => "drgnx-agent-panel-fail",
            FaceId::AgentPanelRun => "drgnx-agent-panel-run",
            FaceId::AgentPanelYou => "drgnx-agent-panel-you",
            FaceId::AgentPanelMdEmph => "drgnx-agent-panel-md-emph",
            FaceId::AgentPanelMdStrong => "drgnx-agent-panel-md-strong",
            FaceId::AgentPanelMdStrike => "drgnx-agent-panel-md-strike",
            FaceId::AgentPanelMdLink => "drgnx-agent-panel-md-link",
            FaceId::AgentPanelMdCode => "drgnx-agent-panel-md-code",
            FaceId::AgentPanelMdHeading => "drgnx-agent-panel-md-heading",
            FaceId::AgentPanelMdQuote => "drgnx-agent-panel-md-quote",
            FaceId::AgentPanelMdRule => "drgnx-agent-panel-md-rule",
            FaceId::AgentPanelAdded => "drgnx-agent-panel-added",
            FaceId::AgentPanelRemoved => "drgnx-agent-panel-removed",
            FaceId::AgentPanelContext => "drgnx-agent-panel-context",
            FaceId::AgentPanelOutput => "drgnx-agent-panel-output",
            FaceId::AgentSettingsHeading => "drgnx-agent-settings-heading",
            FaceId::AgentSettingsDim => "drgnx-agent-settings-dim",
            FaceId::AgentSettingsOk => "drgnx-agent-settings-ok",
            FaceId::AgentSettingsProblem => "drgnx-agent-settings-problem",
            FaceId::AgentSettingsWarning => "drgnx-agent-settings-warning",
            FaceId::AiGhost => "drgnx-ai-ghost",
            FaceId::PluginsHeading => "drgnx-plugins-heading",
            FaceId::PluginsLabel => "drgnx-plugins-label",
            FaceId::PluginsWarn => "drgnx-plugins-warn",
            FaceId::RemoteConnected => "drgnx-remote-connected",
            FaceId::RemoteLost => "drgnx-remote-lost",
            FaceId::ReplaceMatch => "drgnx-replace-match",
            FaceId::ReplaceCurrent => "drgnx-replace-current",
            FaceId::ReplaceOld => "drgnx-replace-old",
            FaceId::ReplaceNew => "drgnx-replace-new",
            FaceId::ReplaceDim => "drgnx-replace-dim",
            FaceId::ReplaceChip => "drgnx-replace-chip",
            FaceId::ReplaceChipOn => "drgnx-replace-chip-on",
            FaceId::ReplaceOn => "drgnx-replace-on",
            FaceId::ReplaceCtx => "drgnx-replace-ctx",
            FaceId::ReplaceKind => "drgnx-replace-kind",
            FaceId::ReplaceFolder => "drgnx-replace-folder",
            FaceId::ReplaceSymbol => "drgnx-replace-symbol",
            FaceId::ReplaceScore => "drgnx-replace-score",
            FaceId::ReplacePreviewHead => "drgnx-replace-preview-head",
            FaceId::ReplacePreviewDef => "drgnx-replace-preview-def",
            FaceId::ReplacePreviewNumber => "drgnx-replace-preview-number",
            FaceId::ReplacePreviewDel => "drgnx-replace-preview-del",
            FaceId::ReplacePreviewAdd => "drgnx-replace-preview-add",
            FaceId::ReplacePreviewWordOld => "drgnx-replace-preview-word-old",
            FaceId::ReplacePreviewWordNew => "drgnx-replace-preview-word-new",
            FaceId::ReplacePreviewKept => "drgnx-replace-preview-kept",
            FaceId::ReplacePreviewGroup => "drgnx-replace-preview-group",
            FaceId::ReplaceTickOn => "drgnx-replace-tick-on",
            FaceId::ReplaceTickMark => "drgnx-replace-tick-mark",
            FaceId::ReplaceTickOff => "drgnx-replace-tick-off",
            FaceId::ReplaceSheetKey => "drgnx-replace-sheet-key",
            FaceId::ReplaceSheetCode => "drgnx-replace-sheet-code",
            FaceId::ReplacePlus => "drgnx-replace-plus",
            FaceId::ReplaceMinus => "drgnx-replace-minus",
            FaceId::ReplaceSheetRule => "drgnx-replace-sheet-rule",
            FaceId::ReplaceSheetSelected => "drgnx-replace-sheet-selected",
            FaceId::ReplacePreviewEmpty => "drgnx-replace-preview-empty",
            FaceId::ReviewCritical => "drgnx-review-critical",
            FaceId::ReviewImportant => "drgnx-review-important",
            FaceId::ReviewMinor => "drgnx-review-minor",
            FaceId::RunnersNumber => "drgnx-runners-number",
            FaceId::RunnersName => "drgnx-runners-name",
            FaceId::RunnersReady => "drgnx-runners-ready",
            FaceId::RunnersOut => "drgnx-runners-out",
            FaceId::RunnersReason => "drgnx-runners-reason",
            FaceId::RunnersHeader => "drgnx-runners-header",
            FaceId::RunnersDim => "drgnx-runners-dim",
            FaceId::RunnersRunning => "drgnx-runners-running",
            FaceId::RunnersAttention => "drgnx-runners-attention",
            FaceId::RunnersError => "drgnx-runners-error",
            FaceId::RunnersSubtle => "drgnx-runners-subtle",
            FaceId::RunnersOs => "drgnx-runners-os",
            FaceId::ScmSection => "drgnx-scm-section",
            FaceId::ScmDeleted => "drgnx-scm-deleted",
            FaceId::ScmLane => "drgnx-scm-lane",
            FaceId::ScmIncoming => "drgnx-scm-incoming",
            FaceId::ScmOutgoing => "drgnx-scm-outgoing",
            FaceId::ScmRef => "drgnx-scm-ref",
            FaceId::SearchEditFile => "drgnx-search-edit-file",
            FaceId::SearchEditNumber => "drgnx-search-edit-number",
            FaceId::SearchEditContext => "drgnx-search-edit-context",
            FaceId::SearchEditEdited => "drgnx-search-edit-edited",
            FaceId::SearchEditDeleted => "drgnx-search-edit-deleted",
            FaceId::SearchEditConflict => "drgnx-search-edit-conflict",
            FaceId::SearchEditHeld => "drgnx-search-edit-held",
            FaceId::SearchHandoffChip => "drgnx-search-handoff-chip",
            FaceId::SearchHandoffTitle => "drgnx-search-handoff-title",
            FaceId::ShortcutsHeading => "drgnx-shortcuts-heading",
            FaceId::ShortcutsDim => "drgnx-shortcuts-dim",
            FaceId::ShortcutsKey => "drgnx-shortcuts-key",
            FaceId::ShortcutsOn => "drgnx-shortcuts-on",
            FaceId::ShortcutsConflict => "drgnx-shortcuts-conflict",
            FaceId::ShortcutsWarning => "drgnx-shortcuts-warning",
            FaceId::TermDefault => "drgnx-term-default",
            FaceId::TermSelection => "drgnx-term-selection",
            FaceId::TermSearch => "drgnx-term-search",
            FaceId::TermSearchSelected => "drgnx-term-search-selected",
            FaceId::TermCursor => "drgnx-term-cursor",
            FaceId::TermImageAlt => "drgnx-term-image-alt",
            FaceId::WorkBar => "drgnx-work-bar",
            FaceId::WorkBarRest => "drgnx-work-bar-rest",
            FaceId::WorkFlowText => "drgnx-work-flow-text",
            FaceId::WorkFlowDetailText => "drgnx-work-flow-detail-text",
            FaceId::WorkFlowSection => "drgnx-work-flow-section",
            FaceId::WorkFlowAgent => "drgnx-work-flow-agent",
            FaceId::WorkFlowLabel => "drgnx-work-flow-label",
            FaceId::WorkFlowKey => "drgnx-work-flow-key",
            FaceId::WorkFlowHeading => "drgnx-work-flow-heading",
            FaceId::WorkFlowChipOk => "drgnx-work-flow-chip-ok",
            FaceId::WorkFlowChipRun => "drgnx-work-flow-chip-run",
            FaceId::WorkFlowChipHeld => "drgnx-work-flow-chip-held",
            FaceId::WorkFlowChipErr => "drgnx-work-flow-chip-err",
            FaceId::WorkFlowChipWait => "drgnx-work-flow-chip-wait",
            FaceId::WorkFlowCard => "drgnx-work-flow-card",
            FaceId::WorkFlowCardText => "drgnx-work-flow-card-text",
            FaceId::WorkFlowCardLabel => "drgnx-work-flow-card-label",
            FaceId::WorkFlowCardHeading => "drgnx-work-flow-card-heading",
            FaceId::WorkFlowCode => "drgnx-work-flow-code",
            FaceId::WorkFlowCardCode => "drgnx-work-flow-card-code",
            FaceId::WorkBand => "drgnx-work-band",
            FaceId::WorkDim => "drgnx-work-dim",
            FaceId::WorkCard => "drgnx-work-card",
            FaceId::WorkPane => "drgnx-work-pane",
            FaceId::WorkTitle => "drgnx-work-title",
            FaceId::WorkMeta => "drgnx-work-meta",
            FaceId::WorkSelected => "drgnx-work-selected",
            FaceId::WorkChain => "drgnx-work-chain",
            FaceId::WorkOverlap => "drgnx-work-overlap",
            FaceId::WorkNeedsYou => "drgnx-work-needs-you",
            FaceId::WorkEdge => "drgnx-work-edge",
            FaceId::WorkEdgeStrong => "drgnx-work-edge-strong",
            FaceId::WorkTailOutline => "drgnx-work-tail-outline",
            FaceId::WorkLabel => "drgnx-work-label",
            FaceId::WorkLensTitle => "drgnx-work-lens-title",
            FaceId::WorkLensRail => "drgnx-work-lens-rail",
            FaceId::WorkLensSeg => "drgnx-work-lens-seg",
            FaceId::WorkLensCurrent => "drgnx-work-lens-current",
            FaceId::WorkLensKey => "drgnx-work-lens-key",
            FaceId::WorkChip => "drgnx-work-chip",
            FaceId::WorkStepNumber => "drgnx-work-step-number",
            FaceId::WorkThought => "drgnx-work-thought",
            FaceId::WorkPlus => "drgnx-work-plus",
            FaceId::WorkMinus => "drgnx-work-minus",
            FaceId::WorkNeedsYouKey => "drgnx-work-needs-you-key",
            FaceId::WorkWho1 => "drgnx-work-who-1",
            FaceId::WorkWho2 => "drgnx-work-who-2",
            FaceId::WorkWho3 => "drgnx-work-who-3",
            FaceId::WorkWho4 => "drgnx-work-who-4",
            FaceId::WorkWho5 => "drgnx-work-who-5",
            FaceId::WorkWho6 => "drgnx-work-who-6",
            FaceId::WorkNew => "drgnx-work-new",
            FaceId::WorkAgent1 => "drgnx-work-agent-1",
            FaceId::WorkAgent2 => "drgnx-work-agent-2",
            FaceId::WorkAgent3 => "drgnx-work-agent-3",
            FaceId::WorkAgent4 => "drgnx-work-agent-4",
            FaceId::WorkAgent5 => "drgnx-work-agent-5",
            FaceId::WorkAgent6 => "drgnx-work-agent-6",
            FaceId::WorkSegRead => "drgnx-work-seg-read",
            FaceId::WorkSegEdit => "drgnx-work-seg-edit",
            FaceId::WorkSegTool => "drgnx-work-seg-tool",
            FaceId::WorkSegThink => "drgnx-work-seg-think",
            FaceId::WorkSegJob => "drgnx-work-seg-job",
            FaceId::WorkSegWait => "drgnx-work-seg-wait",
            FaceId::Chip => "drgnx-chip",
            FaceId::Badge => "drgnx-badge",
            FaceId::KitChipAccentSolid => "drgnx-kit-chip-accent-solid",
            FaceId::Button => "drgnx-button",
            FaceId::ButtonHover => "drgnx-button-hover",
            FaceId::ButtonPressed => "drgnx-button-pressed",
            FaceId::FocusRing => "drgnx-focus-ring",
            FaceId::CardTop => "drgnx-card-top",
            FaceId::CardMid => "drgnx-card-mid",
            FaceId::CardBottom => "drgnx-card-bottom",
            FaceId::CardSingle => "drgnx-card-single",
            FaceId::CardSelTop => "drgnx-card-sel-top",
            FaceId::CardSelMid => "drgnx-card-sel-mid",
            FaceId::CardSelBottom => "drgnx-card-sel-bottom",
            FaceId::CardSelSingle => "drgnx-card-sel-single",
            FaceId::InlayHint => "drgnx-inlay-hint",
            FaceId::LookBridgeLabel => "drgnx-look-bridge-label",
            FaceId::LookBridgeFileModified => "drgnx-look-bridge-file-modified",
            FaceId::LookBridgeFileNew => "drgnx-look-bridge-file-new",
            FaceId::LookBridgeFileDeleted => "drgnx-look-bridge-file-deleted",
            FaceId::Quickhelp => "drgnx-quickhelp",
            FaceId::QuickhelpTitle => "drgnx-quickhelp-title",
            FaceId::QuickhelpDataTip => "drgnx-quickhelp-data-tip",
            FaceId::StartTitle => "drgnx-start-title",
            FaceId::StartKey => "drgnx-start-key",
            FaceId::StartQuiet => "drgnx-start-quiet",
            FaceId::StatusbarWaiting => "drgnx-statusbar-waiting",
            FaceId::Statusbar => "drgnx-statusbar",
            FaceId::StatusbarHover => "drgnx-statusbar-hover",
            FaceId::Topline => "drgnx-topline",
            FaceId::ToplineHover => "drgnx-topline-hover",
            FaceId::ToplineStrong => "drgnx-topline-strong",
            FaceId::KitRow => "drgnx-kit-row",
            FaceId::KitButtonPrimary => "drgnx-kit-button-primary",
            FaceId::KitButtonSecondary => "drgnx-kit-button-secondary",
            FaceId::KitButtonQuiet => "drgnx-kit-button-quiet",
            FaceId::KitButtonDanger => "drgnx-kit-button-danger",
            FaceId::KitKeyHintCap => "drgnx-kit-key-hint-cap",
            FaceId::KitKeyHintMenu => "drgnx-kit-key-hint-menu",
            FaceId::KitAgentMark => "drgnx-kit-agent-mark",
            FaceId::KitProgress => "drgnx-kit-progress",
            FaceId::KitProgressFill => "drgnx-kit-progress-fill",
            FaceId::KitProgressMeterFill => "drgnx-kit-progress-meter-fill",
            FaceId::KitProgressMeterNear => "drgnx-kit-progress-meter-near",
            FaceId::KitProgressMeterReached => "drgnx-kit-progress-meter-reached",
            FaceId::KitProgressMeterTick => "drgnx-kit-progress-meter-tick",
            FaceId::KitProgressMeterTickNear => "drgnx-kit-progress-meter-tick-near",
            FaceId::KitProgressMeterSpan => "drgnx-kit-progress-meter-span",
            FaceId::KitProgressMeterOutline => "drgnx-kit-progress-meter-outline",
            FaceId::KitSectionHeader => "drgnx-kit-section-header",
            FaceId::KitCardPlainSingle => "drgnx-kit-card-plain-single",
            FaceId::KitCardPlainTop => "drgnx-kit-card-plain-top",
            FaceId::KitCardPlainMid => "drgnx-kit-card-plain-mid",
            FaceId::KitCardPlainBottom => "drgnx-kit-card-plain-bottom",
            FaceId::KitCardNeedsYouSingle => "drgnx-kit-card-needs-you-single",
            FaceId::KitCardNeedsYouTop => "drgnx-kit-card-needs-you-top",
            FaceId::KitCardNeedsYouMid => "drgnx-kit-card-needs-you-mid",
            FaceId::KitCardNeedsYouBottom => "drgnx-kit-card-needs-you-bottom",
            FaceId::KitCardSelectedSingle => "drgnx-kit-card-selected-single",
            FaceId::KitCardSelectedTop => "drgnx-kit-card-selected-top",
            FaceId::KitCardSelectedMid => "drgnx-kit-card-selected-mid",
            FaceId::KitCardSelectedBottom => "drgnx-kit-card-selected-bottom",
            FaceId::KitChipNeutralSoft => "drgnx-kit-chip-neutral-soft",
            FaceId::KitChipAccentSoft => "drgnx-kit-chip-accent-soft",
            FaceId::KitChipWarnSoft => "drgnx-kit-chip-warn-soft",
            FaceId::KitChipOkSoft => "drgnx-kit-chip-ok-soft",
            FaceId::KitChipErrorSoft => "drgnx-kit-chip-error-soft",
            FaceId::KitChipNeutralSolid => "drgnx-kit-chip-neutral-solid",
            FaceId::KitChipWarnSolid => "drgnx-kit-chip-warn-solid",
            FaceId::KitChipOkSolid => "drgnx-kit-chip-ok-solid",
            FaceId::KitChipErrorSolid => "drgnx-kit-chip-error-solid",
            FaceId::KitStatusDotDone => "drgnx-kit-status-dot-done",
            FaceId::KitStatusDotRunning => "drgnx-kit-status-dot-running",
            FaceId::KitStatusDotNeedsYou => "drgnx-kit-status-dot-needs-you",
            FaceId::KitStatusDotIdle => "drgnx-kit-status-dot-idle",
            FaceId::KitStatusDotError => "drgnx-kit-status-dot-error",
            FaceId::KitRangeBar => "drgnx-kit-range-bar",
            FaceId::KitRangeBarForecast => "drgnx-kit-range-bar-forecast",
            FaceId::KitRangeBarTail => "drgnx-kit-range-bar-tail",
            FaceId::KitRangeBarLate => "drgnx-kit-range-bar-late",
            FaceId::KitRangeBarWait => "drgnx-kit-range-bar-wait",
            FaceId::KitRangeBarSegRead => "drgnx-kit-range-bar-seg-read",
            FaceId::KitRangeBarSegSearch => "drgnx-kit-range-bar-seg-search",
            FaceId::KitRangeBarSegWeb => "drgnx-kit-range-bar-seg-web",
            FaceId::KitRangeBarSegThink => "drgnx-kit-range-bar-seg-think",
            FaceId::KitRangeBarSegEdit => "drgnx-kit-range-bar-seg-edit",
            FaceId::KitRangeBarSegTest => "drgnx-kit-range-bar-seg-test",
            FaceId::KitRangeBarSegJob => "drgnx-kit-range-bar-seg-job",
            FaceId::KitRangeBarSegWait => "drgnx-kit-range-bar-seg-wait",
            FaceId::KitTimeAxis => "drgnx-kit-time-axis",
            FaceId::KitTimeAxisNow => "drgnx-kit-time-axis-now",
            FaceId::KitTab => "drgnx-kit-tab",
            FaceId::KitTabCurrent => "drgnx-kit-tab-current",
            FaceId::KitTabCurrentInactive => "drgnx-kit-tab-current-inactive",
            FaceId::KitTabPanelCurrent => "drgnx-kit-tab-panel-current",
            FaceId::KitTabPreview => "drgnx-kit-tab-preview",
            FaceId::KitQuestionCard => "drgnx-kit-question-card",
            FaceId::KitQuestionCardHead => "drgnx-kit-question-card-head",
            FaceId::KitSegmented => "drgnx-kit-segmented",
            FaceId::KitSegmentedCurrent => "drgnx-kit-segmented-current",
            FaceId::KitDiffBlockHead => "drgnx-kit-diff-block-head",
            FaceId::KitDiffBlockHunk => "drgnx-kit-diff-block-hunk",
            FaceId::KitDiffBlockCtx => "drgnx-kit-diff-block-ctx",
            FaceId::KitDiffBlockAdd => "drgnx-kit-diff-block-add",
            FaceId::KitDiffBlockDel => "drgnx-kit-diff-block-del",
            FaceId::KitEmptyState => "drgnx-kit-empty-state",
            FaceId::KitTextInput => "drgnx-kit-text-input",
            FaceId::KitTextInputMultiTop => "drgnx-kit-text-input-multi-top",
            FaceId::KitTextInputMultiMid => "drgnx-kit-text-input-multi-mid",
            FaceId::KitTextInputMultiBottom => "drgnx-kit-text-input-multi-bottom",
            FaceId::KitRailItem => "drgnx-kit-rail-item",
            FaceId::KitRailItemCurrent => "drgnx-kit-rail-item-current",
            FaceId::KitRailItemBar => "drgnx-kit-rail-item-bar",
            FaceId::KitRailItemDot => "drgnx-kit-rail-item-dot",
            FaceId::KitToast => "drgnx-kit-toast",
            FaceId::KitTooltip => "drgnx-kit-tooltip",
        }
    }

    /// The face named NAME, if drgnx defines it.
    pub fn from_name(name: &str) -> Option<FaceId> {
        Some(match name {
            "default" => FaceId::Default,
            "bold" => FaceId::Bold,
            "italic" => FaceId::Italic,
            "shadow" => FaceId::Shadow,
            "error" => FaceId::Error,
            "warning" => FaceId::Warning,
            "success" => FaceId::Success,
            "link" => FaceId::Link,
            "highlight" => FaceId::Highlight,
            "drgnx-agents-hooks-refused" => FaceId::AgentsHooksRefused,
            "drgnx-agents-hooks-note" => FaceId::AgentsHooksNote,
            "drgnx-agents-hooks-changed" => FaceId::AgentsHooksChanged,
            "drgnx-agents-hooks-busy" => FaceId::AgentsHooksBusy,
            "drgnx-context-system" => FaceId::ContextSystem,
            "drgnx-context-tools" => FaceId::ContextTools,
            "drgnx-context-files" => FaceId::ContextFiles,
            "drgnx-context-tool-output" => FaceId::ContextToolOutput,
            "drgnx-context-conversation" => FaceId::ContextConversation,
            "drgnx-context-free" => FaceId::ContextFree,
            "drgnx-surface-gap" => FaceId::SurfaceGap,
            "drgnx-surface-panel" => FaceId::SurfacePanel,
            "drgnx-surface-raised" => FaceId::SurfaceRaised,
            "drgnx-surface-overlay" => FaceId::SurfaceOverlay,
            "drgnx-text-muted" => FaceId::TextMuted,
            "drgnx-text-subtle" => FaceId::TextSubtle,
            "drgnx-text-disabled" => FaceId::TextDisabled,
            "drgnx-border" => FaceId::Border,
            "drgnx-border-strong" => FaceId::BorderStrong,
            "drgnx-border-subtle" => FaceId::BorderSubtle,
            "drgnx-accent" => FaceId::Accent,
            "drgnx-hover" => FaceId::Hover,
            "drgnx-selected" => FaceId::Selected,
            "drgnx-selected-quiet" => FaceId::SelectedQuiet,
            "drgnx-selected-inactive" => FaceId::SelectedInactive,
            "drgnx-row-selected" => FaceId::RowSelected,
            "drgnx-selected-secondary" => FaceId::SelectedSecondary,
            "drgnx-focus" => FaceId::Focus,
            "drgnx-status-attention" => FaceId::StatusAttention,
            "drgnx-chip-attention" => FaceId::ChipAttention,
            "drgnx-tint-warn" => FaceId::TintWarn,
            "drgnx-control" => FaceId::Control,
            "drgnx-control-primary" => FaceId::ControlPrimary,
            "drgnx-pill" => FaceId::Pill,
            "drgnx-pill-on" => FaceId::PillOn,
            "drgnx-focus-line" => FaceId::FocusLine,
            "drgnx-pill-accent" => FaceId::PillAccent,
            "drgnx-pill-agent" => FaceId::PillAgent,
            "drgnx-agent-1" => FaceId::Agent1,
            "drgnx-agent-2" => FaceId::Agent2,
            "drgnx-agent-3" => FaceId::Agent3,
            "drgnx-agent-4" => FaceId::Agent4,
            "drgnx-agent-5" => FaceId::Agent5,
            "drgnx-agent-6" => FaceId::Agent6,
            "drgnx-agent-7" => FaceId::Agent7,
            "drgnx-agent-8" => FaceId::Agent8,
            "drgnx-agent-9" => FaceId::Agent9,
            "drgnx-agent-10" => FaceId::Agent10,
            "drgnx-agent-11" => FaceId::Agent11,
            "drgnx-agent-12" => FaceId::Agent12,
            "drgnx-control-hidden" => FaceId::ControlHidden,
            "drgnx-hover-row" => FaceId::HoverRow,
            "drgnx-history-compare-heading" => FaceId::HistoryCompareHeading,
            "drgnx-history-compare-by" => FaceId::HistoryCompareBy,
            "drgnx-history-heading" => FaceId::HistoryHeading,
            "drgnx-history-effect" => FaceId::HistoryEffect,
            "drgnx-history-label" => FaceId::HistoryLabel,
            "drgnx-marks-added" => FaceId::MarksAdded,
            "drgnx-marks-changed" => FaceId::MarksChanged,
            "drgnx-marks-deleted" => FaceId::MarksDeleted,
            "drgnx-marks-error" => FaceId::MarksError,
            "drgnx-marks-warning" => FaceId::MarksWarning,
            "drgnx-marks-info" => FaceId::MarksInfo,
            "drgnx-marks-hit" => FaceId::MarksHit,
            "drgnx-marks-bookmark" => FaceId::MarksBookmark,
            "drgnx-marks-symbol" => FaceId::MarksSymbol,
            "drgnx-marks-agent" => FaceId::MarksAgent,
            "drgnx-modal-normal" => FaceId::ModalNormal,
            "drgnx-modal-insert" => FaceId::ModalInsert,
            "drgnx-modal-visual" => FaceId::ModalVisual,
            "drgnx-modal-emacs" => FaceId::ModalEmacs,
            "drgnx-palette-footer" => FaceId::PaletteFooter,
            "drgnx-keycap" => FaceId::Keycap,
            "drgnx-palette-group" => FaceId::PaletteGroup,
            "drgnx-palette-match" => FaceId::PaletteMatch,
            "drgnx-palette-asked" => FaceId::PaletteAsked,
            "drgnx-quick-open-match" => FaceId::QuickOpenMatch,
            "drgnx-ruler-view" => FaceId::RulerView,
            "drgnx-say-label" => FaceId::SayLabel,
            "drgnx-say-agent" => FaceId::SayAgent,
            "drgnx-say-warning" => FaceId::SayWarning,
            "drgnx-sheet-heading" => FaceId::SheetHeading,
            "drgnx-trust-restricted" => FaceId::TrustRestricted,
            "drgnx-ui-text" => FaceId::UiText,
            "drgnx-ui-heading" => FaceId::UiHeading,
            "drgnx-ui-caption" => FaceId::UiCaption,
            "drgnx-ui-title" => FaceId::UiTitle,
            "drgnx-code-small" => FaceId::CodeSmall,
            "drgnx-agent-prose" => FaceId::AgentProse,
            "drgnx-terminal" => FaceId::Terminal,
            "drgnx-status-ok" => FaceId::StatusOk,
            "drgnx-status-info" => FaceId::StatusInfo,
            "drgnx-status-warn" => FaceId::StatusWarn,
            "drgnx-status-fail" => FaceId::StatusFail,
            "drgnx-status-needs-you" => FaceId::StatusNeedsYou,
            "drgnx-ui-button" => FaceId::UiButton,
            "drgnx-ui-button-primary" => FaceId::UiButtonPrimary,
            "drgnx-ui-close" => FaceId::UiClose,
            "drgnx-buffers-close" => FaceId::BuffersClose,
            "drgnx-buffers-modified" => FaceId::BuffersModified,
            "drgnx-buffers-active" => FaceId::BuffersActive,
            "drgnx-chrome-crumb" => FaceId::ChromeCrumb,
            "drgnx-explorer-root" => FaceId::ExplorerRoot,
            "drgnx-explorer-directory" => FaceId::ExplorerDirectory,
            "drgnx-explorer-file" => FaceId::ExplorerFile,
            "drgnx-explorer-guide" => FaceId::ExplorerGuide,
            "drgnx-explorer-selected" => FaceId::ExplorerSelected,
            "drgnx-git-modified" => FaceId::GitModified,
            "drgnx-git-added" => FaceId::GitAdded,
            "drgnx-git-deleted" => FaceId::GitDeleted,
            "drgnx-git-conflict" => FaceId::GitConflict,
            "drgnx-git-ignored" => FaceId::GitIgnored,
            "drgnx-grid-drop" => FaceId::GridDrop,
            "drgnx-outline-current" => FaceId::OutlineCurrent,
            "drgnx-view-match" => FaceId::ViewMatch,
            "drgnx-view-chain" => FaceId::ViewChain,
            "drgnx-view-lit" => FaceId::ViewLit,
            "drgnx-view-stale" => FaceId::ViewStale,
            "drgnx-view-selected" => FaceId::ViewSelected,
            "drgnx-term-color-0" => FaceId::TermColor0,
            "drgnx-term-color-1" => FaceId::TermColor1,
            "drgnx-term-color-2" => FaceId::TermColor2,
            "drgnx-term-color-3" => FaceId::TermColor3,
            "drgnx-term-color-4" => FaceId::TermColor4,
            "drgnx-term-color-5" => FaceId::TermColor5,
            "drgnx-term-color-6" => FaceId::TermColor6,
            "drgnx-term-color-7" => FaceId::TermColor7,
            "drgnx-term-color-8" => FaceId::TermColor8,
            "drgnx-term-color-9" => FaceId::TermColor9,
            "drgnx-term-color-10" => FaceId::TermColor10,
            "drgnx-term-color-11" => FaceId::TermColor11,
            "drgnx-term-color-12" => FaceId::TermColor12,
            "drgnx-term-color-13" => FaceId::TermColor13,
            "drgnx-term-color-14" => FaceId::TermColor14,
            "drgnx-term-color-15" => FaceId::TermColor15,
            "drgnx-term-faint" => FaceId::TermFaint,
            "drgnx-term-bold" => FaceId::TermBold,
            "drgnx-wb-bar" => FaceId::WbBar,
            "drgnx-wb-section" => FaceId::WbSection,
            "drgnx-wb-island-title" => FaceId::WbIslandTitle,
            "drgnx-wb-island-control" => FaceId::WbIslandControl,
            "drgnx-fold-summary" => FaceId::FoldSummary,
            "drgnx-fold-name" => FaceId::FoldName,
            "drgnx-minimap-peek-header" => FaceId::MinimapPeekHeader,
            "drgnx-minimap-label" => FaceId::MinimapLabel,
            "drgnx-sticky" => FaceId::Sticky,
            "drgnx-sticky-line" => FaceId::StickyLine,
            "drgnx-marks-pin" => FaceId::MarksPin,
            "drgnx-blame" => FaceId::Blame,
            "drgnx-debug-bisect-good" => FaceId::DebugBisectGood,
            "drgnx-debug-bisect-bad" => FaceId::DebugBisectBad,
            "drgnx-debug-bisect-skip" => FaceId::DebugBisectSkip,
            "drgnx-debug-console-stderr" => FaceId::DebugConsoleStderr,
            "drgnx-debug-console-important" => FaceId::DebugConsoleImportant,
            "drgnx-debug-console-console" => FaceId::DebugConsoleConsole,
            "drgnx-debug-console-input" => FaceId::DebugConsoleInput,
            "drgnx-debug-console-result" => FaceId::DebugConsoleResult,
            "drgnx-debug-console-logpoint" => FaceId::DebugConsoleLogpoint,
            "drgnx-debug-console-source" => FaceId::DebugConsoleSource,
            "drgnx-debug-console-time" => FaceId::DebugConsoleTime,
            "drgnx-debug-console-count" => FaceId::DebugConsoleCount,
            "drgnx-debug-console-stale" => FaceId::DebugConsoleStale,
            "drgnx-debug-console-prompt" => FaceId::DebugConsolePrompt,
            "drgnx-debug-console-bold" => FaceId::DebugConsoleBold,
            "drgnx-debug-console-faint" => FaceId::DebugConsoleFaint,
            "drgnx-debug-console-italic" => FaceId::DebugConsoleItalic,
            "drgnx-debug-console-underline" => FaceId::DebugConsoleUnderline,
            "drgnx-debug-disassembly-address" => FaceId::DebugDisassemblyAddress,
            "drgnx-debug-disassembly-bytes" => FaceId::DebugDisassemblyBytes,
            "drgnx-debug-disassembly-source" => FaceId::DebugDisassemblySource,
            "drgnx-debug-disassembly-mnemonic" => FaceId::DebugDisassemblyMnemonic,
            "drgnx-debug-disassembly-register" => FaceId::DebugDisassemblyRegister,
            "drgnx-debug-disassembly-symbol" => FaceId::DebugDisassemblySymbol,
            "drgnx-debug-disassembly-place" => FaceId::DebugDisassemblyPlace,
            "drgnx-debug-disassembly-step" => FaceId::DebugDisassemblyStep,
            "drgnx-debug-fork-same" => FaceId::DebugForkSame,
            "drgnx-debug-fork-differs" => FaceId::DebugForkDiffers,
            "drgnx-debug-fork-heading" => FaceId::DebugForkHeading,
            "drgnx-debug-breakpoint" => FaceId::DebugBreakpoint,
            "drgnx-debug-unverified" => FaceId::DebugUnverified,
            "drgnx-debug-hover" => FaceId::DebugHover,
            "drgnx-debug-stopped" => FaceId::DebugStopped,
            "drgnx-debug-frame" => FaceId::DebugFrame,
            "drgnx-debug-exception" => FaceId::DebugException,
            "drgnx-debug-agent-ring" => FaceId::DebugAgentRing,
            "drgnx-debug-stopped-line" => FaceId::DebugStoppedLine,
            "drgnx-debug-frame-line" => FaceId::DebugFrameLine,
            "drgnx-debug-exception-line" => FaceId::DebugExceptionLine,
            "drgnx-debug-exception-card" => FaceId::DebugExceptionCard,
            "drgnx-debug-exception-title" => FaceId::DebugExceptionTitle,
            "drgnx-debug-exception-hint" => FaceId::DebugExceptionHint,
            "drgnx-debug-breakpoint-inline" => FaceId::DebugBreakpointInline,
            "drgnx-debug-ruler-breakpoint" => FaceId::DebugRulerBreakpoint,
            "drgnx-debug-ruler-unverified" => FaceId::DebugRulerUnverified,
            "drgnx-debug-ruler-stop" => FaceId::DebugRulerStop,
            "drgnx-debug-breakpoint-candidate" => FaceId::DebugBreakpointCandidate,
            "drgnx-debug-inline-value" => FaceId::DebugInlineValue,
            "drgnx-debug-inline-value-changed" => FaceId::DebugInlineValueChanged,
            "drgnx-debug-heap-card" => FaceId::DebugHeapCard,
            "drgnx-debug-heap-title" => FaceId::DebugHeapTitle,
            "drgnx-debug-heap-type" => FaceId::DebugHeapType,
            "drgnx-debug-heap-name" => FaceId::DebugHeapName,
            "drgnx-debug-heap-value" => FaceId::DebugHeapValue,
            "drgnx-debug-heap-string" => FaceId::DebugHeapString,
            "drgnx-debug-heap-reference" => FaceId::DebugHeapReference,
            "drgnx-debug-heap-cut" => FaceId::DebugHeapCut,
            "drgnx-debug-heap-changed" => FaceId::DebugHeapChanged,
            "drgnx-debug-heap-gone" => FaceId::DebugHeapGone,
            "drgnx-debug-hypothesis-open" => FaceId::DebugHypothesisOpen,
            "drgnx-debug-hypothesis-confirmed" => FaceId::DebugHypothesisConfirmed,
            "drgnx-debug-hypothesis-rejected" => FaceId::DebugHypothesisRejected,
            "drgnx-debug-memory-address" => FaceId::DebugMemoryAddress,
            "drgnx-debug-memory-unreadable" => FaceId::DebugMemoryUnreadable,
            "drgnx-debug-memory-cursor" => FaceId::DebugMemoryCursor,
            "drgnx-debug-share-warning" => FaceId::DebugShareWarning,
            "drgnx-debug-share-warning-icon" => FaceId::DebugShareWarningIcon,
            "drgnx-debug-share-code" => FaceId::DebugShareCode,
            "drgnx-debug-share-code-edge" => FaceId::DebugShareCodeEdge,
            "drgnx-debug-share-label" => FaceId::DebugShareLabel,
            "drgnx-debug-share-path" => FaceId::DebugSharePath,
            "drgnx-debug-share-note" => FaceId::DebugShareNote,
            "drgnx-debug-probe" => FaceId::DebugProbe,
            "drgnx-debug-probe-values" => FaceId::DebugProbeValues,
            "drgnx-debug-timeline-head" => FaceId::DebugTimelineHead,
            "drgnx-debug-timeline-dim" => FaceId::DebugTimelineDim,
            "drgnx-debug-timeline-step" => FaceId::DebugTimelineStep,
            "drgnx-debug-timeline-current" => FaceId::DebugTimelineCurrent,
            "drgnx-debug-past-banner" => FaceId::DebugPastBanner,
            "drgnx-debug-past-line" => FaceId::DebugPastLine,
            "drgnx-debug-not-what-ran" => FaceId::DebugNotWhatRan,
            "drgnx-debug-view-section" => FaceId::DebugViewSection,
            "drgnx-debug-view-scope" => FaceId::DebugViewScope,
            "drgnx-debug-view-name" => FaceId::DebugViewName,
            "drgnx-debug-view-value" => FaceId::DebugViewValue,
            "drgnx-debug-view-string" => FaceId::DebugViewString,
            "drgnx-debug-view-number" => FaceId::DebugViewNumber,
            "drgnx-debug-view-type" => FaceId::DebugViewType,
            "drgnx-debug-view-changed" => FaceId::DebugViewChanged,
            "drgnx-debug-view-error" => FaceId::DebugViewError,
            "drgnx-debug-view-link" => FaceId::DebugViewLink,
            "drgnx-debug-view-chip" => FaceId::DebugViewChip,
            "drgnx-debug-view-chip-quiet" => FaceId::DebugViewChipQuiet,
            "drgnx-debug-view-place" => FaceId::DebugViewPlace,
            "drgnx-debug-view-condition" => FaceId::DebugViewCondition,
            "drgnx-debug-view-current" => FaceId::DebugViewCurrent,
            "drgnx-debug-view-tick" => FaceId::DebugViewTick,
            "drgnx-debug-view-breakpoint" => FaceId::DebugViewBreakpoint,
            "drgnx-debug-view-breakpoint-off" => FaceId::DebugViewBreakpointOff,
            "drgnx-debug-view-guide" => FaceId::DebugViewGuide,
            "drgnx-debug-view-dim" => FaceId::DebugViewDim,
            "drgnx-debug-view-start" => FaceId::DebugViewStart,
            "drgnx-debug-view-picker" => FaceId::DebugViewPicker,
            "drgnx-debug-tip-name" => FaceId::DebugTipName,
            "drgnx-debug-tip-number" => FaceId::DebugTipNumber,
            "drgnx-debug-tip-string" => FaceId::DebugTipString,
            "drgnx-debug-tip-value" => FaceId::DebugTipValue,
            "drgnx-debug-tip-type" => FaceId::DebugTipType,
            "drgnx-hunk-added" => FaceId::HunkAdded,
            "drgnx-hunk-changed" => FaceId::HunkChanged,
            "drgnx-hunk-deleted" => FaceId::HunkDeleted,
            "drgnx-notebook-cell" => FaceId::NotebookCell,
            "drgnx-notebook-cell-selected" => FaceId::NotebookCellSelected,
            "drgnx-notebook-head" => FaceId::NotebookHead,
            "drgnx-notebook-prompt" => FaceId::NotebookPrompt,
            "drgnx-notebook-run-button" => FaceId::NotebookRunButton,
            "drgnx-notebook-tool" => FaceId::NotebookTool,
            "drgnx-notebook-chip" => FaceId::NotebookChip,
            "drgnx-notebook-panel" => FaceId::NotebookPanel,
            "drgnx-notebook-chip-type" => FaceId::NotebookChipType,
            "drgnx-notebook-output" => FaceId::NotebookOutput,
            "drgnx-notebook-error" => FaceId::NotebookError,
            "drgnx-notebook-stale" => FaceId::NotebookStale,
            "drgnx-notebook-cut" => FaceId::NotebookCut,
            "drgnx-notebook-error-row" => FaceId::NotebookErrorRow,
            "drgnx-notebook-current-row" => FaceId::NotebookCurrentRow,
            "drgnx-notebook-inverse" => FaceId::NotebookInverse,
            "drgnx-agent-panel-perm-head" => FaceId::AgentPanelPermHead,
            "drgnx-agent-panel-lens" => FaceId::AgentPanelLens,
            "drgnx-agent-panel-lens-on" => FaceId::AgentPanelLensOn,
            "drgnx-agent-panel-tag" => FaceId::AgentPanelTag,
            "drgnx-agent-panel-tag-on" => FaceId::AgentPanelTagOn,
            "drgnx-agent-panel-title" => FaceId::AgentPanelTitle,
            "drgnx-agent-panel-subtle" => FaceId::AgentPanelSubtle,
            "drgnx-agent-panel-chip" => FaceId::AgentPanelChip,
            "drgnx-agent-panel-code" => FaceId::AgentPanelCode,
            "drgnx-agent-panel-gap" => FaceId::AgentPanelGap,
            "drgnx-agent-panel-warn" => FaceId::AgentPanelWarn,
            "drgnx-agent-panel-ok" => FaceId::AgentPanelOk,
            "drgnx-agent-panel-fail" => FaceId::AgentPanelFail,
            "drgnx-agent-panel-run" => FaceId::AgentPanelRun,
            "drgnx-agent-panel-you" => FaceId::AgentPanelYou,
            "drgnx-agent-panel-md-emph" => FaceId::AgentPanelMdEmph,
            "drgnx-agent-panel-md-strong" => FaceId::AgentPanelMdStrong,
            "drgnx-agent-panel-md-strike" => FaceId::AgentPanelMdStrike,
            "drgnx-agent-panel-md-link" => FaceId::AgentPanelMdLink,
            "drgnx-agent-panel-md-code" => FaceId::AgentPanelMdCode,
            "drgnx-agent-panel-md-heading" => FaceId::AgentPanelMdHeading,
            "drgnx-agent-panel-md-quote" => FaceId::AgentPanelMdQuote,
            "drgnx-agent-panel-md-rule" => FaceId::AgentPanelMdRule,
            "drgnx-agent-panel-added" => FaceId::AgentPanelAdded,
            "drgnx-agent-panel-removed" => FaceId::AgentPanelRemoved,
            "drgnx-agent-panel-context" => FaceId::AgentPanelContext,
            "drgnx-agent-panel-output" => FaceId::AgentPanelOutput,
            "drgnx-agent-settings-heading" => FaceId::AgentSettingsHeading,
            "drgnx-agent-settings-dim" => FaceId::AgentSettingsDim,
            "drgnx-agent-settings-ok" => FaceId::AgentSettingsOk,
            "drgnx-agent-settings-problem" => FaceId::AgentSettingsProblem,
            "drgnx-agent-settings-warning" => FaceId::AgentSettingsWarning,
            "drgnx-ai-ghost" => FaceId::AiGhost,
            "drgnx-plugins-heading" => FaceId::PluginsHeading,
            "drgnx-plugins-label" => FaceId::PluginsLabel,
            "drgnx-plugins-warn" => FaceId::PluginsWarn,
            "drgnx-remote-connected" => FaceId::RemoteConnected,
            "drgnx-remote-lost" => FaceId::RemoteLost,
            "drgnx-replace-match" => FaceId::ReplaceMatch,
            "drgnx-replace-current" => FaceId::ReplaceCurrent,
            "drgnx-replace-old" => FaceId::ReplaceOld,
            "drgnx-replace-new" => FaceId::ReplaceNew,
            "drgnx-replace-dim" => FaceId::ReplaceDim,
            "drgnx-replace-chip" => FaceId::ReplaceChip,
            "drgnx-replace-chip-on" => FaceId::ReplaceChipOn,
            "drgnx-replace-on" => FaceId::ReplaceOn,
            "drgnx-replace-ctx" => FaceId::ReplaceCtx,
            "drgnx-replace-kind" => FaceId::ReplaceKind,
            "drgnx-replace-folder" => FaceId::ReplaceFolder,
            "drgnx-replace-symbol" => FaceId::ReplaceSymbol,
            "drgnx-replace-score" => FaceId::ReplaceScore,
            "drgnx-replace-preview-head" => FaceId::ReplacePreviewHead,
            "drgnx-replace-preview-def" => FaceId::ReplacePreviewDef,
            "drgnx-replace-preview-number" => FaceId::ReplacePreviewNumber,
            "drgnx-replace-preview-del" => FaceId::ReplacePreviewDel,
            "drgnx-replace-preview-add" => FaceId::ReplacePreviewAdd,
            "drgnx-replace-preview-word-old" => FaceId::ReplacePreviewWordOld,
            "drgnx-replace-preview-word-new" => FaceId::ReplacePreviewWordNew,
            "drgnx-replace-preview-kept" => FaceId::ReplacePreviewKept,
            "drgnx-replace-preview-group" => FaceId::ReplacePreviewGroup,
            "drgnx-replace-tick-on" => FaceId::ReplaceTickOn,
            "drgnx-replace-tick-mark" => FaceId::ReplaceTickMark,
            "drgnx-replace-tick-off" => FaceId::ReplaceTickOff,
            "drgnx-replace-sheet-key" => FaceId::ReplaceSheetKey,
            "drgnx-replace-sheet-code" => FaceId::ReplaceSheetCode,
            "drgnx-replace-plus" => FaceId::ReplacePlus,
            "drgnx-replace-minus" => FaceId::ReplaceMinus,
            "drgnx-replace-sheet-rule" => FaceId::ReplaceSheetRule,
            "drgnx-replace-sheet-selected" => FaceId::ReplaceSheetSelected,
            "drgnx-replace-preview-empty" => FaceId::ReplacePreviewEmpty,
            "drgnx-review-critical" => FaceId::ReviewCritical,
            "drgnx-review-important" => FaceId::ReviewImportant,
            "drgnx-review-minor" => FaceId::ReviewMinor,
            "drgnx-runners-number" => FaceId::RunnersNumber,
            "drgnx-runners-name" => FaceId::RunnersName,
            "drgnx-runners-ready" => FaceId::RunnersReady,
            "drgnx-runners-out" => FaceId::RunnersOut,
            "drgnx-runners-reason" => FaceId::RunnersReason,
            "drgnx-runners-header" => FaceId::RunnersHeader,
            "drgnx-runners-dim" => FaceId::RunnersDim,
            "drgnx-runners-running" => FaceId::RunnersRunning,
            "drgnx-runners-attention" => FaceId::RunnersAttention,
            "drgnx-runners-error" => FaceId::RunnersError,
            "drgnx-runners-subtle" => FaceId::RunnersSubtle,
            "drgnx-runners-os" => FaceId::RunnersOs,
            "drgnx-scm-section" => FaceId::ScmSection,
            "drgnx-scm-deleted" => FaceId::ScmDeleted,
            "drgnx-scm-lane" => FaceId::ScmLane,
            "drgnx-scm-incoming" => FaceId::ScmIncoming,
            "drgnx-scm-outgoing" => FaceId::ScmOutgoing,
            "drgnx-scm-ref" => FaceId::ScmRef,
            "drgnx-search-edit-file" => FaceId::SearchEditFile,
            "drgnx-search-edit-number" => FaceId::SearchEditNumber,
            "drgnx-search-edit-context" => FaceId::SearchEditContext,
            "drgnx-search-edit-edited" => FaceId::SearchEditEdited,
            "drgnx-search-edit-deleted" => FaceId::SearchEditDeleted,
            "drgnx-search-edit-conflict" => FaceId::SearchEditConflict,
            "drgnx-search-edit-held" => FaceId::SearchEditHeld,
            "drgnx-search-handoff-chip" => FaceId::SearchHandoffChip,
            "drgnx-search-handoff-title" => FaceId::SearchHandoffTitle,
            "drgnx-shortcuts-heading" => FaceId::ShortcutsHeading,
            "drgnx-shortcuts-dim" => FaceId::ShortcutsDim,
            "drgnx-shortcuts-key" => FaceId::ShortcutsKey,
            "drgnx-shortcuts-on" => FaceId::ShortcutsOn,
            "drgnx-shortcuts-conflict" => FaceId::ShortcutsConflict,
            "drgnx-shortcuts-warning" => FaceId::ShortcutsWarning,
            "drgnx-term-default" => FaceId::TermDefault,
            "drgnx-term-selection" => FaceId::TermSelection,
            "drgnx-term-search" => FaceId::TermSearch,
            "drgnx-term-search-selected" => FaceId::TermSearchSelected,
            "drgnx-term-cursor" => FaceId::TermCursor,
            "drgnx-term-image-alt" => FaceId::TermImageAlt,
            "drgnx-work-bar" => FaceId::WorkBar,
            "drgnx-work-bar-rest" => FaceId::WorkBarRest,
            "drgnx-work-flow-text" => FaceId::WorkFlowText,
            "drgnx-work-flow-detail-text" => FaceId::WorkFlowDetailText,
            "drgnx-work-flow-section" => FaceId::WorkFlowSection,
            "drgnx-work-flow-agent" => FaceId::WorkFlowAgent,
            "drgnx-work-flow-label" => FaceId::WorkFlowLabel,
            "drgnx-work-flow-key" => FaceId::WorkFlowKey,
            "drgnx-work-flow-heading" => FaceId::WorkFlowHeading,
            "drgnx-work-flow-chip-ok" => FaceId::WorkFlowChipOk,
            "drgnx-work-flow-chip-run" => FaceId::WorkFlowChipRun,
            "drgnx-work-flow-chip-held" => FaceId::WorkFlowChipHeld,
            "drgnx-work-flow-chip-err" => FaceId::WorkFlowChipErr,
            "drgnx-work-flow-chip-wait" => FaceId::WorkFlowChipWait,
            "drgnx-work-flow-card" => FaceId::WorkFlowCard,
            "drgnx-work-flow-card-text" => FaceId::WorkFlowCardText,
            "drgnx-work-flow-card-label" => FaceId::WorkFlowCardLabel,
            "drgnx-work-flow-card-heading" => FaceId::WorkFlowCardHeading,
            "drgnx-work-flow-code" => FaceId::WorkFlowCode,
            "drgnx-work-flow-card-code" => FaceId::WorkFlowCardCode,
            "drgnx-work-band" => FaceId::WorkBand,
            "drgnx-work-dim" => FaceId::WorkDim,
            "drgnx-work-card" => FaceId::WorkCard,
            "drgnx-work-pane" => FaceId::WorkPane,
            "drgnx-work-title" => FaceId::WorkTitle,
            "drgnx-work-meta" => FaceId::WorkMeta,
            "drgnx-work-selected" => FaceId::WorkSelected,
            "drgnx-work-chain" => FaceId::WorkChain,
            "drgnx-work-overlap" => FaceId::WorkOverlap,
            "drgnx-work-needs-you" => FaceId::WorkNeedsYou,
            "drgnx-work-edge" => FaceId::WorkEdge,
            "drgnx-work-edge-strong" => FaceId::WorkEdgeStrong,
            "drgnx-work-tail-outline" => FaceId::WorkTailOutline,
            "drgnx-work-label" => FaceId::WorkLabel,
            "drgnx-work-lens-title" => FaceId::WorkLensTitle,
            "drgnx-work-lens-rail" => FaceId::WorkLensRail,
            "drgnx-work-lens-seg" => FaceId::WorkLensSeg,
            "drgnx-work-lens-current" => FaceId::WorkLensCurrent,
            "drgnx-work-lens-key" => FaceId::WorkLensKey,
            "drgnx-work-chip" => FaceId::WorkChip,
            "drgnx-work-step-number" => FaceId::WorkStepNumber,
            "drgnx-work-thought" => FaceId::WorkThought,
            "drgnx-work-plus" => FaceId::WorkPlus,
            "drgnx-work-minus" => FaceId::WorkMinus,
            "drgnx-work-needs-you-key" => FaceId::WorkNeedsYouKey,
            "drgnx-work-who-1" => FaceId::WorkWho1,
            "drgnx-work-who-2" => FaceId::WorkWho2,
            "drgnx-work-who-3" => FaceId::WorkWho3,
            "drgnx-work-who-4" => FaceId::WorkWho4,
            "drgnx-work-who-5" => FaceId::WorkWho5,
            "drgnx-work-who-6" => FaceId::WorkWho6,
            "drgnx-work-new" => FaceId::WorkNew,
            "drgnx-work-agent-1" => FaceId::WorkAgent1,
            "drgnx-work-agent-2" => FaceId::WorkAgent2,
            "drgnx-work-agent-3" => FaceId::WorkAgent3,
            "drgnx-work-agent-4" => FaceId::WorkAgent4,
            "drgnx-work-agent-5" => FaceId::WorkAgent5,
            "drgnx-work-agent-6" => FaceId::WorkAgent6,
            "drgnx-work-seg-read" => FaceId::WorkSegRead,
            "drgnx-work-seg-edit" => FaceId::WorkSegEdit,
            "drgnx-work-seg-tool" => FaceId::WorkSegTool,
            "drgnx-work-seg-think" => FaceId::WorkSegThink,
            "drgnx-work-seg-job" => FaceId::WorkSegJob,
            "drgnx-work-seg-wait" => FaceId::WorkSegWait,
            "drgnx-chip" => FaceId::Chip,
            "drgnx-badge" => FaceId::Badge,
            "drgnx-kit-chip-accent-solid" => FaceId::KitChipAccentSolid,
            "drgnx-button" => FaceId::Button,
            "drgnx-button-hover" => FaceId::ButtonHover,
            "drgnx-button-pressed" => FaceId::ButtonPressed,
            "drgnx-focus-ring" => FaceId::FocusRing,
            "drgnx-card-top" => FaceId::CardTop,
            "drgnx-card-mid" => FaceId::CardMid,
            "drgnx-card-bottom" => FaceId::CardBottom,
            "drgnx-card-single" => FaceId::CardSingle,
            "drgnx-card-sel-top" => FaceId::CardSelTop,
            "drgnx-card-sel-mid" => FaceId::CardSelMid,
            "drgnx-card-sel-bottom" => FaceId::CardSelBottom,
            "drgnx-card-sel-single" => FaceId::CardSelSingle,
            "drgnx-inlay-hint" => FaceId::InlayHint,
            "drgnx-look-bridge-label" => FaceId::LookBridgeLabel,
            "drgnx-look-bridge-file-modified" => FaceId::LookBridgeFileModified,
            "drgnx-look-bridge-file-new" => FaceId::LookBridgeFileNew,
            "drgnx-look-bridge-file-deleted" => FaceId::LookBridgeFileDeleted,
            "drgnx-quickhelp" => FaceId::Quickhelp,
            "drgnx-quickhelp-title" => FaceId::QuickhelpTitle,
            "drgnx-quickhelp-data-tip" => FaceId::QuickhelpDataTip,
            "drgnx-start-title" => FaceId::StartTitle,
            "drgnx-start-key" => FaceId::StartKey,
            "drgnx-start-quiet" => FaceId::StartQuiet,
            "drgnx-statusbar-waiting" => FaceId::StatusbarWaiting,
            "drgnx-statusbar" => FaceId::Statusbar,
            "drgnx-statusbar-hover" => FaceId::StatusbarHover,
            "drgnx-topline" => FaceId::Topline,
            "drgnx-topline-hover" => FaceId::ToplineHover,
            "drgnx-topline-strong" => FaceId::ToplineStrong,
            "drgnx-kit-row" => FaceId::KitRow,
            "drgnx-kit-button-primary" => FaceId::KitButtonPrimary,
            "drgnx-kit-button-secondary" => FaceId::KitButtonSecondary,
            "drgnx-kit-button-quiet" => FaceId::KitButtonQuiet,
            "drgnx-kit-button-danger" => FaceId::KitButtonDanger,
            "drgnx-kit-key-hint-cap" => FaceId::KitKeyHintCap,
            "drgnx-kit-key-hint-menu" => FaceId::KitKeyHintMenu,
            "drgnx-kit-agent-mark" => FaceId::KitAgentMark,
            "drgnx-kit-progress" => FaceId::KitProgress,
            "drgnx-kit-progress-fill" => FaceId::KitProgressFill,
            "drgnx-kit-progress-meter-fill" => FaceId::KitProgressMeterFill,
            "drgnx-kit-progress-meter-near" => FaceId::KitProgressMeterNear,
            "drgnx-kit-progress-meter-reached" => FaceId::KitProgressMeterReached,
            "drgnx-kit-progress-meter-tick" => FaceId::KitProgressMeterTick,
            "drgnx-kit-progress-meter-tick-near" => FaceId::KitProgressMeterTickNear,
            "drgnx-kit-progress-meter-span" => FaceId::KitProgressMeterSpan,
            "drgnx-kit-progress-meter-outline" => FaceId::KitProgressMeterOutline,
            "drgnx-kit-section-header" => FaceId::KitSectionHeader,
            "drgnx-kit-card-plain-single" => FaceId::KitCardPlainSingle,
            "drgnx-kit-card-plain-top" => FaceId::KitCardPlainTop,
            "drgnx-kit-card-plain-mid" => FaceId::KitCardPlainMid,
            "drgnx-kit-card-plain-bottom" => FaceId::KitCardPlainBottom,
            "drgnx-kit-card-needs-you-single" => FaceId::KitCardNeedsYouSingle,
            "drgnx-kit-card-needs-you-top" => FaceId::KitCardNeedsYouTop,
            "drgnx-kit-card-needs-you-mid" => FaceId::KitCardNeedsYouMid,
            "drgnx-kit-card-needs-you-bottom" => FaceId::KitCardNeedsYouBottom,
            "drgnx-kit-card-selected-single" => FaceId::KitCardSelectedSingle,
            "drgnx-kit-card-selected-top" => FaceId::KitCardSelectedTop,
            "drgnx-kit-card-selected-mid" => FaceId::KitCardSelectedMid,
            "drgnx-kit-card-selected-bottom" => FaceId::KitCardSelectedBottom,
            "drgnx-kit-chip-neutral-soft" => FaceId::KitChipNeutralSoft,
            "drgnx-kit-chip-accent-soft" => FaceId::KitChipAccentSoft,
            "drgnx-kit-chip-warn-soft" => FaceId::KitChipWarnSoft,
            "drgnx-kit-chip-ok-soft" => FaceId::KitChipOkSoft,
            "drgnx-kit-chip-error-soft" => FaceId::KitChipErrorSoft,
            "drgnx-kit-chip-neutral-solid" => FaceId::KitChipNeutralSolid,
            "drgnx-kit-chip-warn-solid" => FaceId::KitChipWarnSolid,
            "drgnx-kit-chip-ok-solid" => FaceId::KitChipOkSolid,
            "drgnx-kit-chip-error-solid" => FaceId::KitChipErrorSolid,
            "drgnx-kit-status-dot-done" => FaceId::KitStatusDotDone,
            "drgnx-kit-status-dot-running" => FaceId::KitStatusDotRunning,
            "drgnx-kit-status-dot-needs-you" => FaceId::KitStatusDotNeedsYou,
            "drgnx-kit-status-dot-idle" => FaceId::KitStatusDotIdle,
            "drgnx-kit-status-dot-error" => FaceId::KitStatusDotError,
            "drgnx-kit-range-bar" => FaceId::KitRangeBar,
            "drgnx-kit-range-bar-forecast" => FaceId::KitRangeBarForecast,
            "drgnx-kit-range-bar-tail" => FaceId::KitRangeBarTail,
            "drgnx-kit-range-bar-late" => FaceId::KitRangeBarLate,
            "drgnx-kit-range-bar-wait" => FaceId::KitRangeBarWait,
            "drgnx-kit-range-bar-seg-read" => FaceId::KitRangeBarSegRead,
            "drgnx-kit-range-bar-seg-search" => FaceId::KitRangeBarSegSearch,
            "drgnx-kit-range-bar-seg-web" => FaceId::KitRangeBarSegWeb,
            "drgnx-kit-range-bar-seg-think" => FaceId::KitRangeBarSegThink,
            "drgnx-kit-range-bar-seg-edit" => FaceId::KitRangeBarSegEdit,
            "drgnx-kit-range-bar-seg-test" => FaceId::KitRangeBarSegTest,
            "drgnx-kit-range-bar-seg-job" => FaceId::KitRangeBarSegJob,
            "drgnx-kit-range-bar-seg-wait" => FaceId::KitRangeBarSegWait,
            "drgnx-kit-time-axis" => FaceId::KitTimeAxis,
            "drgnx-kit-time-axis-now" => FaceId::KitTimeAxisNow,
            "drgnx-kit-tab" => FaceId::KitTab,
            "drgnx-kit-tab-current" => FaceId::KitTabCurrent,
            "drgnx-kit-tab-current-inactive" => FaceId::KitTabCurrentInactive,
            "drgnx-kit-tab-panel-current" => FaceId::KitTabPanelCurrent,
            "drgnx-kit-tab-preview" => FaceId::KitTabPreview,
            "drgnx-kit-question-card" => FaceId::KitQuestionCard,
            "drgnx-kit-question-card-head" => FaceId::KitQuestionCardHead,
            "drgnx-kit-segmented" => FaceId::KitSegmented,
            "drgnx-kit-segmented-current" => FaceId::KitSegmentedCurrent,
            "drgnx-kit-diff-block-head" => FaceId::KitDiffBlockHead,
            "drgnx-kit-diff-block-hunk" => FaceId::KitDiffBlockHunk,
            "drgnx-kit-diff-block-ctx" => FaceId::KitDiffBlockCtx,
            "drgnx-kit-diff-block-add" => FaceId::KitDiffBlockAdd,
            "drgnx-kit-diff-block-del" => FaceId::KitDiffBlockDel,
            "drgnx-kit-empty-state" => FaceId::KitEmptyState,
            "drgnx-kit-text-input" => FaceId::KitTextInput,
            "drgnx-kit-text-input-multi-top" => FaceId::KitTextInputMultiTop,
            "drgnx-kit-text-input-multi-mid" => FaceId::KitTextInputMultiMid,
            "drgnx-kit-text-input-multi-bottom" => FaceId::KitTextInputMultiBottom,
            "drgnx-kit-rail-item" => FaceId::KitRailItem,
            "drgnx-kit-rail-item-current" => FaceId::KitRailItemCurrent,
            "drgnx-kit-rail-item-bar" => FaceId::KitRailItemBar,
            "drgnx-kit-rail-item-dot" => FaceId::KitRailItemDot,
            "drgnx-kit-toast" => FaceId::KitToast,
            "drgnx-kit-tooltip" => FaceId::KitTooltip,
            _ => return None,
        })
    }

    /// `drgnx-agent-K`, by K.
    pub const AGENT: [FaceId; 12] = [FaceId::Agent1, FaceId::Agent2, FaceId::Agent3, FaceId::Agent4, FaceId::Agent5, FaceId::Agent6, FaceId::Agent7, FaceId::Agent8, FaceId::Agent9, FaceId::Agent10, FaceId::Agent11, FaceId::Agent12];

    /// `drgnx-term-color-K`, by K.
    pub const TERM_COLOR: [FaceId; 16] = [FaceId::TermColor0, FaceId::TermColor1, FaceId::TermColor2, FaceId::TermColor3, FaceId::TermColor4, FaceId::TermColor5, FaceId::TermColor6, FaceId::TermColor7, FaceId::TermColor8, FaceId::TermColor9, FaceId::TermColor10, FaceId::TermColor11, FaceId::TermColor12, FaceId::TermColor13, FaceId::TermColor14, FaceId::TermColor15];

    /// `drgnx-work-agent-K`, by K.
    pub const WORK_AGENT: [FaceId; 6] = [FaceId::WorkAgent1, FaceId::WorkAgent2, FaceId::WorkAgent3, FaceId::WorkAgent4, FaceId::WorkAgent5, FaceId::WorkAgent6];

    /// `drgnx-work-who-K`, by K.
    pub const WORK_WHO: [FaceId; 6] = [FaceId::WorkWho1, FaceId::WorkWho2, FaceId::WorkWho3, FaceId::WorkWho4, FaceId::WorkWho5, FaceId::WorkWho6];
}
