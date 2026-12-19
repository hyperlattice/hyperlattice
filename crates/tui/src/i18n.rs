use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    #[default]
    English,
    Spanish,
    French,
    German,
    Japanese,
}

impl Language {
    pub const ALL: [Self; 5] = [
        Self::English,
        Self::Spanish,
        Self::French,
        Self::German,
        Self::Japanese,
    ];

    pub const fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Spanish => "es",
            Self::French => "fr",
            Self::German => "de",
            Self::Japanese => "ja",
        }
    }

    pub fn from_code(value: &str) -> Option<Self> {
        let normalized = value.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "en" | "english" => Some(Self::English),
            "es" | "spanish" | "español" | "espanol" => Some(Self::Spanish),
            "fr" | "french" | "français" | "francais" => Some(Self::French),
            "de" | "german" | "deutsch" => Some(Self::German),
            "ja" | "jp" | "japanese" | "日本語" => Some(Self::Japanese),
            _ => None,
        }
    }

    pub const fn native_name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Spanish => "Español",
            Self::French => "Français",
            Self::German => "Deutsch",
            Self::Japanese => "日本語",
        }
    }

    pub const fn english_name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Spanish => "Spanish",
            Self::French => "French",
            Self::German => "German",
            Self::Japanese => "Japanese",
        }
    }

    pub fn display_name(self) -> String {
        if self == Self::English {
            self.native_name().to_owned()
        } else {
            format!("{} ({})", self.native_name(), self.english_name())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    // Settings pages
    SettingsAccountsTitle,
    SettingsProvidersTitle,
    SettingsThemeTitle,
    SettingsLanguageTitle,
    SettingsKeybindingsTitle,
    SettingsDefaultsTitle,
    SettingsNodesTitle,
    SettingsHintApply,
    SettingsHintRebind,
    SettingsHintNodes,
    SettingsHintDefault,
    SettingsFilter,
    SettingsUnassigned,
    SettingsActive,
    SettingsDefault,
    SettingsChecking,
    SettingsNoPreferredAccount,
    SettingsNoFederatedPeers,
    SettingsOnline,
    SettingsOffline,
    SettingsAccountsHint,
    SettingsJustNow,
    SettingsSignedOut,

    // Sidebar
    SidebarChats,
    SidebarAccounts,
    SidebarSettingsLink,
    SidebarUsage,
    SidebarNoChatsMatch,
    SidebarNoMatchingChats,

    // Header
    HeaderChatToggle,
    HeaderAddPaneHint,
    HeaderClosePanel,

    // Help overlay
    HelpTitle,
    HelpFooter,
    HelpSectionPrompt,
    HelpSectionChats,
    HelpSectionSplitScreen,
    HelpSectionModelAndModes,
    HelpSectionTranscript,
    HelpSectionWorkspace,
    HelpSendOrSteer,
    HelpQueueFollowUp,
    HelpSendNextChat,
    HelpNewLine,
    HelpEditLastQueued,
    HelpInspectQueued,
    HelpStashPrompt,
    HelpPasteLargeInline,
    HelpSteerOldestQueued,
    HelpSlashCommands,
    HelpRunShellCommand,
    HelpSearchPromptHistory,
    HelpEditInExternalEditor,
    HelpCloseOrCancel,
    HelpNewChatInFolder,
    HelpFindChatsFoldersCommands,
    HelpToggleChatsList,
    HelpRestoreArchivedChat,
    HelpMoveChatUpDown,
    HelpNextPrevChat,
    HelpReturnPreviousChat,
    HelpJumpToChatByNumber,
    HelpConversationTree,
    HelpHandoffToNode,
    HelpAddShellPane,
    HelpGridOfChats,
    HelpOpenShellPane,
    HelpOpenShellPaneBelow,
    HelpToggleMainChat,
    HelpCloseFocusedPane,
    HelpShowHideSidePanel,
    HelpFocusNextPane,
    HelpPrefixSplitFocusTabs,
    HelpPrefixOverlays,
    HelpPrefixRailZoomMouse,
    HelpChooseModel,
    HelpRaiseLowerReasoning,
    HelpCycleBuildPlanMode,
    HelpChoosePermissionMode,
    HelpToggleFastMode,
    HelpSwitchAccount,
    HelpSearchTranscript,
    HelpPrevNextPrompt,
    HelpCopyLastResponse,
    HelpExpandAllToolOutput,
    HelpToggleThinking,
    HelpPlainTextScrollback,
    HelpClearViewKeepHistory,
    HelpReviewGitChanges,
    HelpSwitchOrCreateBranch,
    HelpContextAndTokenUse,
    HelpSettings,
    HelpThisList,
    HelpQuit,

    // Dialogs
    DialogOtherCustomPrompt,
    DialogConfirmCustomAnswer,
    DialogQuestionMultiHint,
    DialogQuestionSingleHint,
    DialogAttachFilePrompt,
    DialogAttachFileHint,
    DialogAttachments,
    DialogPlanApproveBuild,
    DialogPlanApproveAutoAccept,
    DialogPlanRevisePrompt,
    DialogPlanSendRevisionHint,
    DialogPlanChoiceHint,
}

pub const fn t(lang: Language, key: Key) -> &'static str {
    match key {
        Key::SettingsAccountsTitle => match lang {
            Language::English => "Accounts & usage",
            Language::Spanish => "Cuentas y uso",
            Language::French => "Comptes et utilisation",
            Language::German => "Konten & Nutzung",
            Language::Japanese => "アカウントと使用状況",
        },
        Key::SettingsProvidersTitle => match lang {
            Language::English => "Providers",
            Language::Spanish => "Proveedores",
            Language::French => "Fournisseurs",
            Language::German => "Anbieter",
            Language::Japanese => "プロバイダー",
        },
        Key::SettingsThemeTitle => match lang {
            Language::English => "Theme",
            Language::Spanish => "Tema",
            Language::French => "Thème",
            Language::German => "Design",
            Language::Japanese => "テーマ",
        },
        Key::SettingsLanguageTitle => match lang {
            Language::English => "Language",
            Language::Spanish => "Idioma",
            Language::French => "Langue",
            Language::German => "Sprache",
            Language::Japanese => "言語",
        },
        Key::SettingsKeybindingsTitle => match lang {
            Language::English => "Keybindings",
            Language::Spanish => "Atajos de teclado",
            Language::French => "Raccourcis clavier",
            Language::German => "Tastenkürzel",
            Language::Japanese => "キーバインド",
        },
        Key::SettingsDefaultsTitle => match lang {
            Language::English => "Default account",
            Language::Spanish => "Cuenta predeterminada",
            Language::French => "Compte par défaut",
            Language::German => "Standardkonto",
            Language::Japanese => "デフォルトアカウント",
        },
        Key::SettingsNodesTitle => match lang {
            Language::English => "Nodes",
            Language::Spanish => "Nodos",
            Language::French => "Nœuds",
            Language::German => "Knoten",
            Language::Japanese => "ノード",
        },
        Key::SettingsHintApply => match lang {
            Language::English => "Enter apply   ·   Tab next page   ·   Esc close",
            Language::Spanish => "Enter aplicar   ·   Tab siguiente   ·   Esc cerrar",
            Language::French => "Entrée appliquer   ·   Tab suivant   ·   Échap fermer",
            Language::German => "Enter anwenden   ·   Tab nächste   ·   Esc schließen",
            Language::Japanese => "Enter 適用   ·   Tab 次のページ   ·   Esc 閉じる",
        },
        Key::SettingsHintRebind => match lang {
            Language::English => {
                "Type to filter   ·   Enter rebind   ·   Tab next page   ·   Esc clear/close"
            }
            Language::Spanish => {
                "Escribe para filtrar   ·   Enter reasignar   ·   Tab siguiente   ·   Esc limpiar/cerrar"
            }
            Language::French => {
                "Tapez pour filtrer   ·   Entrée réattribuer   ·   Tab suivant   ·   Échap effacer/fermer"
            }
            Language::German => {
                "Tippen zum Filtern   ·   Enter neu belegen   ·   Tab nächste   ·   Esc löschen/schließen"
            }
            Language::Japanese => {
                "入力で絞り込み   ·   Enter 変更   ·   Tab 次のページ   ·   Esc クリア/閉じる"
            }
        },
        Key::SettingsFilter => match lang {
            Language::English => "Filter",
            Language::Spanish => "Filtro",
            Language::French => "Filtre",
            Language::German => "Filter",
            Language::Japanese => "フィルター",
        },
        Key::SettingsUnassigned => match lang {
            Language::English => "Unassigned",
            Language::Spanish => "Sin asignar",
            Language::French => "Non attribué",
            Language::German => "Nicht zugewiesen",
            Language::Japanese => "未割り当て",
        },
        Key::SettingsHintNodes => match lang {
            Language::English => "Enter open   ·   d discover   ·   Tab next page   ·   Esc close",
            Language::Spanish => {
                "Enter abrir   ·   d descubrir   ·   Tab siguiente   ·   Esc cerrar"
            }
            Language::French => {
                "Entrée ouvrir   ·   d découvrir   ·   Tab suivant   ·   Échap fermer"
            }
            Language::German => "Enter öffnen   ·   d suchen   ·   Tab nächste   ·   Esc schließen",
            Language::Japanese => "Enter 開く   ·   d 検出   ·   Tab 次のページ   ·   Esc 閉じる",
        },
        Key::SettingsHintDefault => match lang {
            Language::English => "Tab next page   ·   Esc close",
            Language::Spanish => "Tab siguiente   ·   Esc cerrar",
            Language::French => "Tab suivant   ·   Échap fermer",
            Language::German => "Tab nächste   ·   Esc schließen",
            Language::Japanese => "Tab 次のページ   ·   Esc 閉じる",
        },
        Key::SettingsActive => match lang {
            Language::English => "Active",
            Language::Spanish => "Activo",
            Language::French => "Actif",
            Language::German => "Aktiv",
            Language::Japanese => "有効",
        },
        Key::SettingsDefault => match lang {
            Language::English => "Default",
            Language::Spanish => "Predeterminado",
            Language::French => "Par défaut",
            Language::German => "Standard",
            Language::Japanese => "デフォルト",
        },
        Key::SettingsChecking => match lang {
            Language::English => "Checking…",
            Language::Spanish => "Comprobando…",
            Language::French => "Vérification…",
            Language::German => "Wird geprüft…",
            Language::Japanese => "確認中…",
        },
        Key::SettingsNoPreferredAccount => match lang {
            Language::English => "No preferred account",
            Language::Spanish => "Sin cuenta preferida",
            Language::French => "Aucun compte préféré",
            Language::German => "Kein bevorzugtes Konto",
            Language::Japanese => "優先アカウントなし",
        },
        Key::SettingsNoFederatedPeers => match lang {
            Language::English => "No federated peers",
            Language::Spanish => "Sin nodos federados",
            Language::French => "Aucun pair fédéré",
            Language::German => "Keine föderierten Peers",
            Language::Japanese => "連携ノードなし",
        },
        Key::SettingsOnline => match lang {
            Language::English => "online",
            Language::Spanish => "en línea",
            Language::French => "en ligne",
            Language::German => "online",
            Language::Japanese => "オンライン",
        },
        Key::SettingsOffline => match lang {
            Language::English => "offline",
            Language::Spanish => "desconectado",
            Language::French => "hors ligne",
            Language::German => "offline",
            Language::Japanese => "オフライン",
        },
        Key::SettingsAccountsHint => match lang {
            Language::English => {
                "A add  ·  Enter select  ·  X sign out  ·  D remove  ·  R refresh  ·  Esc close"
            }
            Language::Spanish => {
                "A añadir  ·  Enter elegir  ·  X salir  ·  D quitar  ·  R actualizar  ·  Esc cerrar"
            }
            Language::French => {
                "A ajouter  ·  Entrée choisir  ·  X déconnecter  ·  D supprimer  ·  R actualiser  ·  Échap fermer"
            }
            Language::German => {
                "A hinzufügen  ·  Enter wählen  ·  X abmelden  ·  D entfernen  ·  R aktualisieren  ·  Esc schließen"
            }
            Language::Japanese => {
                "A 追加  ·  Enter 選択  ·  X サインアウト  ·  D 削除  ·  R 更新  ·  Esc 閉じる"
            }
        },
        Key::SettingsJustNow => match lang {
            Language::English => "just now",
            Language::Spanish => "ahora mismo",
            Language::French => "à l'instant",
            Language::German => "gerade eben",
            Language::Japanese => "たった今",
        },
        Key::SettingsSignedOut => match lang {
            Language::English => "signed out",
            Language::Spanish => "sesión cerrada",
            Language::French => "déconnecté",
            Language::German => "abgemeldet",
            Language::Japanese => "サインアウト済み",
        },

        Key::SidebarChats => match lang {
            Language::English => " Chats",
            Language::Spanish => " Chats",
            Language::French => " Discussions",
            Language::German => " Chats",
            Language::Japanese => " チャット",
        },
        Key::SidebarAccounts => match lang {
            Language::English => " Accounts",
            Language::Spanish => " Cuentas",
            Language::French => " Comptes",
            Language::German => " Konten",
            Language::Japanese => " アカウント",
        },
        Key::SidebarSettingsLink => match lang {
            Language::English => "≡ Settings",
            Language::Spanish => "≡ Ajustes",
            Language::French => "≡ Paramètres",
            Language::German => "≡ Einstellungen",
            Language::Japanese => "≡ 設定",
        },
        Key::SidebarUsage => match lang {
            Language::English => " Usage",
            Language::Spanish => " Uso",
            Language::French => " Utilisation",
            Language::German => " Nutzung",
            Language::Japanese => " 使用状況",
        },
        Key::SidebarNoChatsMatch => match lang {
            Language::English => "No chats match",
            Language::Spanish => "Ningún chat coincide",
            Language::French => "Aucune discussion",
            Language::German => "Keine Treffer",
            Language::Japanese => "一致するチャットなし",
        },
        Key::SidebarNoMatchingChats => match lang {
            Language::English => " No matching chats",
            Language::Spanish => " Sin chats coincidentes",
            Language::French => " Aucune discussion",
            Language::German => " Keine passenden Chats",
            Language::Japanese => " 一致するチャットなし",
        },

        Key::HeaderChatToggle => match lang {
            Language::English => "+ Chat",
            Language::Spanish => "+ Chat",
            Language::French => "+ Chat",
            Language::German => "+ Chat",
            Language::Japanese => "+ チャット",
        },
        Key::HeaderAddPaneHint => match lang {
            Language::English => " to add a pane",
            Language::Spanish => " para añadir panel",
            Language::French => " pour ajouter",
            Language::German => " für neuen Bereich",
            Language::Japanese => " でペイン追加",
        },
        Key::HeaderClosePanel => match lang {
            Language::English => "Close panel",
            Language::Spanish => "Cerrar panel",
            Language::French => "Fermer le panneau",
            Language::German => "Bereich schließen",
            Language::Japanese => "パネルを閉じる",
        },

        Key::HelpTitle => match lang {
            Language::English => "Keyboard shortcuts",
            Language::Spanish => "Atajos de teclado",
            Language::French => "Raccourcis clavier",
            Language::German => "Tastenkürzel",
            Language::Japanese => "キーボードショートカット",
        },
        Key::HelpFooter => match lang {
            Language::English => "Esc close  ·  Up and Down scroll",
            Language::Spanish => "Esc cerrar  ·  Arriba y Abajo desplazar",
            Language::French => "Échap fermer  ·  Haut et Bas défiler",
            Language::German => "Esc schließen  ·  Hoch und Runter scrollen",
            Language::Japanese => "Esc 閉じる  ·  上下キーでスクロール",
        },
        Key::HelpSectionPrompt => match lang {
            Language::English => "Prompt",
            Language::Spanish => "Mensaje",
            Language::French => "Invite",
            Language::German => "Eingabe",
            Language::Japanese => "プロンプト",
        },
        Key::HelpSectionChats => match lang {
            Language::English => "Chats",
            Language::Spanish => "Chats",
            Language::French => "Discussions",
            Language::German => "Chats",
            Language::Japanese => "チャット",
        },
        Key::HelpSectionSplitScreen => match lang {
            Language::English => "Split screen",
            Language::Spanish => "Pantalla dividida",
            Language::French => "Écran partagé",
            Language::German => "Geteilter Bildschirm",
            Language::Japanese => "画面分割",
        },
        Key::HelpSectionModelAndModes => match lang {
            Language::English => "Model & modes",
            Language::Spanish => "Modelo y modos",
            Language::French => "Modèle et modes",
            Language::German => "Modell & Modi",
            Language::Japanese => "モデルとモード",
        },
        Key::HelpSectionTranscript => match lang {
            Language::English => "Transcript",
            Language::Spanish => "Transcripción",
            Language::French => "Historique",
            Language::German => "Verlauf",
            Language::Japanese => "トランスクリプト",
        },
        Key::HelpSectionWorkspace => match lang {
            Language::English => "Workspace",
            Language::Spanish => "Espacio de trabajo",
            Language::French => "Espace de travail",
            Language::German => "Arbeitsbereich",
            Language::Japanese => "ワークスペース",
        },
        Key::HelpSendOrSteer => match lang {
            Language::English => "Send, or steer the running turn",
            Language::Spanish => "Enviar o redirigir el turno activo",
            Language::French => "Envoyer ou orienter le tour actif",
            Language::German => "Senden oder laufenden Zug lenken",
            Language::Japanese => "送信、または実行中のターンを誘導",
        },
        Key::HelpQueueFollowUp => match lang {
            Language::English => "Queue a follow-up while a turn runs",
            Language::Spanish => "Poner en cola un mensaje en curso",
            Language::French => "Mettre en file pendant un tour",
            Language::German => "Nachfrage während des Zugs einreihen",
            Language::Japanese => "実行中に次のプロンプトをキューに追加",
        },
        Key::HelpSendNextChat => match lang {
            Language::English => "Send and open the next chat",
            Language::Spanish => "Enviar y abrir el siguiente chat",
            Language::French => "Envoyer et ouvrir la suite",
            Language::German => "Senden und nächsten Chat öffnen",
            Language::Japanese => "送信して次のチャットを開く",
        },
        Key::HelpNewLine => match lang {
            Language::English => "New line",
            Language::Spanish => "Nueva línea",
            Language::French => "Nouvelle ligne",
            Language::German => "Neue Zeile",
            Language::Japanese => "改行",
        },
        Key::HelpEditLastQueued => match lang {
            Language::English => "Edit the last queued prompt",
            Language::Spanish => "Editar el último mensaje en cola",
            Language::French => "Modifier le dernier en file",
            Language::German => "Letzte Warteschlangen-Eingabe bearbeiten",
            Language::Japanese => "最後のキュー済みプロンプトを編集",
        },
        Key::HelpInspectQueued => match lang {
            Language::English => "Inspect and manage queued prompts",
            Language::Spanish => "Inspeccionar y gestionar la cola",
            Language::French => "Gérer les messages en file",
            Language::German => "Warteschlange prüfen und verwalten",
            Language::Japanese => "キュー済みプロンプトを確認・管理",
        },
        Key::HelpStashPrompt => match lang {
            Language::English => "Stash or restore the prompt",
            Language::Spanish => "Guardar o restaurar el mensaje",
            Language::French => "Mettre de côté ou restaurer",
            Language::German => "Eingabe zwischenspeichern oder laden",
            Language::Japanese => "プロンプトを一時保存または復元",
        },
        Key::HelpPasteLargeInline => match lang {
            Language::English => "Paste large text inline",
            Language::Spanish => "Pegar texto largo en línea",
            Language::French => "Coller un long texte en ligne",
            Language::German => "Großen Text direkt einfügen",
            Language::Japanese => "長いテキストをインラインで貼り付け",
        },
        Key::HelpSteerOldestQueued => match lang {
            Language::English => "Send the oldest queued prompt now",
            Language::Spanish => "Enviar ahora el más antiguo en cola",
            Language::French => "Envoyer le plus ancien en file",
            Language::German => "Älteste Warteschlangen-Eingabe senden",
            Language::Japanese => "最古のキュー済みプロンプトを今すぐ送信",
        },
        Key::HelpSlashCommands => match lang {
            Language::English => "Slash commands",
            Language::Spanish => "Comandos con barra",
            Language::French => "Commandes slash",
            Language::German => "Slash-Befehle",
            Language::Japanese => "スラッシュコマンド",
        },
        Key::HelpRunShellCommand => match lang {
            Language::English => "Run a shell command",
            Language::Spanish => "Ejecutar un comando de shell",
            Language::French => "Exécuter une commande shell",
            Language::German => "Shell-Befehl ausführen",
            Language::Japanese => "シェルコマンドを実行",
        },
        Key::HelpSearchPromptHistory => match lang {
            Language::English => "Search prompt history",
            Language::Spanish => "Buscar en el historial",
            Language::French => "Rechercher dans l'historique",
            Language::German => "Eingabeverlauf durchsuchen",
            Language::Japanese => "プロンプト履歴を検索",
        },
        Key::HelpEditInExternalEditor => match lang {
            Language::English => "Edit the prompt in your editor",
            Language::Spanish => "Editar el mensaje en tu editor",
            Language::French => "Modifier dans votre éditeur",
            Language::German => "Eingabe im Editor bearbeiten",
            Language::Japanese => "外部エディタでプロンプトを編集",
        },
        Key::HelpCloseOrCancel => match lang {
            Language::English => "Close a menu or cancel the running turn",
            Language::Spanish => "Cerrar menú o cancelar turno activo",
            Language::French => "Fermer un menu ou annuler le tour",
            Language::German => "Menü schließen oder Zug abbrechen",
            Language::Japanese => "メニューを閉じるか実行中のターンを中止",
        },
        Key::HelpNewChatInFolder => match lang {
            Language::English => "New chat in this folder",
            Language::Spanish => "Nuevo chat en esta carpeta",
            Language::French => "Nouveau chat dans ce dossier",
            Language::German => "Neuer Chat in diesem Ordner",
            Language::Japanese => "このフォルダで新しいチャット",
        },
        Key::HelpFindChatsFoldersCommands => match lang {
            Language::English => "Find chats, folders and commands",
            Language::Spanish => "Buscar chats, carpetas y comandos",
            Language::French => "Trouver chats, dossiers et commandes",
            Language::German => "Chats, Ordner und Befehle finden",
            Language::Japanese => "チャット、フォルダ、コマンドを検索",
        },
        Key::HelpToggleChatsList => match lang {
            Language::English => "Show or hide the chats list",
            Language::Spanish => "Mostrar u ocultar la lista de chats",
            Language::French => "Afficher ou masquer les chats",
            Language::German => "Chatliste ein- oder ausblenden",
            Language::Japanese => "チャット一覧の表示/非表示",
        },
        Key::HelpRestoreArchivedChat => match lang {
            Language::English => "Restore the most recently archived chat",
            Language::Spanish => "Restaurar el chat archivado más reciente",
            Language::French => "Restaurer le chat archivé le plus récent",
            Language::German => "Zuletzt archivierten Chat wiederherstellen",
            Language::Japanese => "最近アーカイブしたチャットを復元",
        },
        Key::HelpMoveChatUpDown => match lang {
            Language::English => "Move chat up / down in sidebar",
            Language::Spanish => "Subir / bajar chat",
            Language::French => "Monter / descendre le chat",
            Language::German => "Chat nach oben / unten verschieben",
            Language::Japanese => "チャットを上 / 下へ移動",
        },
        Key::HelpNextPrevChat => match lang {
            Language::English => "Next / previous chat",
            Language::Spanish => "Chat siguiente / anterior",
            Language::French => "Chat suivant / précédent",
            Language::German => "Nächster / vorheriger Chat",
            Language::Japanese => "次 / 前のチャット",
        },
        Key::HelpReturnPreviousChat => match lang {
            Language::English => "Return to the previous chat",
            Language::Spanish => "Volver al chat anterior",
            Language::French => "Revenir au chat précédent",
            Language::German => "Zum vorherigen Chat zurückkehren",
            Language::Japanese => "前のチャットに戻る",
        },
        Key::HelpJumpToChatByNumber => match lang {
            Language::English => "Jump to a chat by number",
            Language::Spanish => "Ir a un chat por número",
            Language::French => "Aller au chat par numéro",
            Language::German => "Per Nummer zum Chat springen",
            Language::Japanese => "番号でチャットへ移動",
        },
        Key::HelpConversationTree => match lang {
            Language::English => "Conversation tree",
            Language::Spanish => "Árbol de conversación",
            Language::French => "Arbre de conversation",
            Language::German => "Gesprächsbaum",
            Language::Japanese => "会話ツリー",
        },
        Key::HelpHandoffToNode => match lang {
            Language::English => "Move chat/workspace to a node",
            Language::Spanish => "Mover chat/espacio a un nodo",
            Language::French => "Déplacer le chat vers un nœud",
            Language::German => "Chat/Workspace auf Knoten verschieben",
            Language::Japanese => "チャット/作業領域をノードへ移動",
        },
        Key::HelpAddShellPane => match lang {
            Language::English => "Add a shell pane (host/auto, --require)",
            Language::Spanish => "Añadir panel shell (host/auto, --require)",
            Language::French => "Ajouter un panneau shell (host/auto)",
            Language::German => "Shell-Bereich hinzufügen (host/auto)",
            Language::Japanese => "シェルペインを追加 (host/auto, --require)",
        },
        Key::HelpGridOfChats => match lang {
            Language::English => "Show a grid of chats",
            Language::Spanish => "Mostrar cuadrícula de chats",
            Language::French => "Afficher une grille de chats",
            Language::German => "Chat-Raster anzeigen",
            Language::Japanese => "チャットをグリッド表示",
        },
        Key::HelpOpenShellPane => match lang {
            Language::English => "Open a shell pane",
            Language::Spanish => "Abrir un panel shell",
            Language::French => "Ouvrir un panneau shell",
            Language::German => "Shell-Bereich öffnen",
            Language::Japanese => "シェルペインを開く",
        },
        Key::HelpOpenShellPaneBelow => match lang {
            Language::English => "Open a shell pane below",
            Language::Spanish => "Abrir un panel shell abajo",
            Language::French => "Ouvrir un panneau shell dessous",
            Language::German => "Shell-Bereich unten öffnen",
            Language::Japanese => "下にシェルペインを開く",
        },
        Key::HelpToggleMainChat => match lang {
            Language::English => "Collapse or show the main chat",
            Language::Spanish => "Contraer o mostrar el chat principal",
            Language::French => "Réduire ou afficher le chat",
            Language::German => "Hauptchat ein- oder ausklappen",
            Language::Japanese => "メインチャットの折りたたみ/表示",
        },
        Key::HelpCloseFocusedPane => match lang {
            Language::English => "Close the focused pane",
            Language::Spanish => "Cerrar el panel enfocado",
            Language::French => "Fermer le panneau actif",
            Language::German => "Fokussierten Bereich schließen",
            Language::Japanese => "フォーカスしたペインを閉じる",
        },
        Key::HelpShowHideSidePanel => match lang {
            Language::English => "Show or hide the side panel",
            Language::Spanish => "Mostrar u ocultar el panel lateral",
            Language::French => "Afficher ou masquer le panneau latéral",
            Language::German => "Seitenpanel ein- oder ausblenden",
            Language::Japanese => "サイドパネルの表示/非表示",
        },
        Key::HelpFocusNextPane => match lang {
            Language::English => "Focus the next pane",
            Language::Spanish => "Enfocar el siguiente panel",
            Language::French => "Activer le panneau suivant",
            Language::German => "Nächsten Bereich fokussieren",
            Language::Japanese => "次のペインにフォーカス",
        },
        Key::HelpPrefixSplitFocusTabs => match lang {
            Language::English => "Split, focus (HJKL swaps), c/1..9 tabs",
            Language::Spanish => "Dividir, enfocar (HJKL intercambia), c/1..9 pestañas",
            Language::French => "Diviser, activer (HJKL échange), c/1..9 onglets",
            Language::German => "Teilen, fokussieren (HJKL tauscht), c/1..9 Tabs",
            Language::Japanese => "分割・フォーカス (HJKL は入替)、c/1..9 タブ",
        },
        Key::HelpPrefixOverlays => match lang {
            Language::English => "GoTo, Machines, Popup, Resize, Copy, Nav",
            Language::Spanish => "Ir a, Máquinas, Popup, Redimensionar, Copiar, Nav",
            Language::French => "Aller à, Machines, Popup, Redimensionner, Copier, Nav",
            Language::German => "Gehe zu, Maschinen, Popup, Größe ändern, Kopieren, Nav",
            Language::Japanese => "GoTo, マシン, ポップアップ, リサイズ, コピー, ナビ",
        },
        Key::HelpPrefixRailZoomMouse => match lang {
            Language::English => "Rail/Zoom/Sync; menu, 2x/3x copy, URL",
            Language::Spanish => "Rail/Zoom/Sync; menú, copia 2x/3x, URL",
            Language::French => "Rail/Zoom/Sync; menu, copie 2x/3x, URL",
            Language::German => "Rail/Zoom/Sync; Menü, 2x/3x Kopie, URL",
            Language::Japanese => "レール/ズーム/同期; メニュー, 2x/3x コピー, URL",
        },
        Key::HelpChooseModel => match lang {
            Language::English => "Choose a model",
            Language::Spanish => "Elegir un modelo",
            Language::French => "Choisir un modèle",
            Language::German => "Modell wählen",
            Language::Japanese => "モデルを選択",
        },
        Key::HelpRaiseLowerReasoning => match lang {
            Language::English => "Raise / lower reasoning",
            Language::Spanish => "Subir / bajar razonamiento",
            Language::French => "Augmenter / réduire la réflexion",
            Language::German => "Denktiefe erhöhen / senken",
            Language::Japanese => "推論レベルを上げる / 下げる",
        },
        Key::HelpCycleBuildPlanMode => match lang {
            Language::English => "Switch build / plan mode",
            Language::Spanish => "Cambiar modo build / plan",
            Language::French => "Basculer mode build / plan",
            Language::German => "Build- / Plan-Modus wechseln",
            Language::Japanese => "Build / Plan モードを切り替え",
        },
        Key::HelpChoosePermissionMode => match lang {
            Language::English => "Choose a permission mode",
            Language::Spanish => "Elegir modo de permisos",
            Language::French => "Choisir le mode d'autorisation",
            Language::German => "Berechtigungsmodus wählen",
            Language::Japanese => "権限モードを選択",
        },
        Key::HelpToggleFastMode => match lang {
            Language::English => "Toggle fast mode",
            Language::Spanish => "Alternar modo rápido",
            Language::French => "Basculer le mode rapide",
            Language::German => "Schnellmodus umschalten",
            Language::Japanese => "高速モードを切り替え",
        },
        Key::HelpSwitchAccount => match lang {
            Language::English => "Switch account",
            Language::Spanish => "Cambiar de cuenta",
            Language::French => "Changer de compte",
            Language::German => "Konto wechseln",
            Language::Japanese => "アカウントを切り替え",
        },
        Key::HelpSearchTranscript => match lang {
            Language::English => "Search the transcript",
            Language::Spanish => "Buscar en la transcripción",
            Language::French => "Rechercher dans l'historique",
            Language::German => "Verlauf durchsuchen",
            Language::Japanese => "トランスクリプトを検索",
        },
        Key::HelpPrevNextPrompt => match lang {
            Language::English => "Previous / next prompt",
            Language::Spanish => "Mensaje anterior / siguiente",
            Language::French => "Invite précédente / suivante",
            Language::German => "Vorherige / nächste Eingabe",
            Language::Japanese => "前 / 次のプロンプト",
        },
        Key::HelpCopyLastResponse => match lang {
            Language::English => "Copy the last response",
            Language::Spanish => "Copiar la última respuesta",
            Language::French => "Copier la dernière réponse",
            Language::German => "Letzte Antwort kopieren",
            Language::Japanese => "最後の応答をコピー",
        },
        Key::HelpExpandAllToolOutput => match lang {
            Language::English => "Expand all tool output",
            Language::Spanish => "Expandir salida de herramientas",
            Language::French => "Déplier toutes les sorties",
            Language::German => "Alle Tool-Ausgaben ausklappen",
            Language::Japanese => "すべてのツール出力を展開",
        },
        Key::HelpToggleThinking => match lang {
            Language::English => "Show or hide thinking",
            Language::Spanish => "Mostrar u ocultar razonamiento",
            Language::French => "Afficher ou masquer la réflexion",
            Language::German => "Denkprozess ein-/ausblenden",
            Language::Japanese => "思考プロセスの表示/非表示",
        },
        Key::HelpPlainTextScrollback => match lang {
            Language::English => "Plain-text scrollback",
            Language::Spanish => "Historial en texto plano",
            Language::French => "Défilement texte brut",
            Language::German => "Klartext-Verlauf",
            Language::Japanese => "プレーンテキスト表示",
        },
        Key::HelpClearViewKeepHistory => match lang {
            Language::English => "Clear the view, keep the history",
            Language::Spanish => "Limpiar vista, conservar historial",
            Language::French => "Effacer la vue, garder l'historique",
            Language::German => "Ansicht leeren, Verlauf behalten",
            Language::Japanese => "履歴を残して画面をクリア",
        },
        Key::HelpReviewGitChanges => match lang {
            Language::English => "Review Git changes",
            Language::Spanish => "Revisar cambios de Git",
            Language::French => "Examiner les changements Git",
            Language::German => "Git-Änderungen prüfen",
            Language::Japanese => "Gitの変更を確認",
        },
        Key::HelpSwitchOrCreateBranch => match lang {
            Language::English => "Switch or create a branch",
            Language::Spanish => "Cambiar o crear una rama",
            Language::French => "Changer ou créer une branche",
            Language::German => "Branch wechseln oder erstellen",
            Language::Japanese => "ブランチの切り替えまたは作成",
        },
        Key::HelpContextAndTokenUse => match lang {
            Language::English => "Context and token use",
            Language::Spanish => "Contexto y uso de tokens",
            Language::French => "Contexte et jetons utilisés",
            Language::German => "Kontext und Token-Nutzung",
            Language::Japanese => "コンテキストとトークン使用量",
        },
        Key::HelpSettings => match lang {
            Language::English => "Settings",
            Language::Spanish => "Ajustes",
            Language::French => "Paramètres",
            Language::German => "Einstellungen",
            Language::Japanese => "設定",
        },
        Key::HelpThisList => match lang {
            Language::English => "This list",
            Language::Spanish => "Esta lista",
            Language::French => "Cette liste",
            Language::German => "Diese Liste",
            Language::Japanese => "この一覧",
        },
        Key::HelpQuit => match lang {
            Language::English => "Quit",
            Language::Spanish => "Salir",
            Language::French => "Quitter",
            Language::German => "Beenden",
            Language::Japanese => "終了",
        },

        Key::DialogOtherCustomPrompt => match lang {
            Language::English => "Other (type custom answer)",
            Language::Spanish => "Otro (escribir respuesta)",
            Language::French => "Autre (réponse personnalisée)",
            Language::German => "Andere (eigene Antwort)",
            Language::Japanese => "その他 (自由入力)",
        },
        Key::DialogConfirmCustomAnswer => match lang {
            Language::English => "Enter/Ctrl+S confirm custom answer  ·  Esc back",
            Language::Spanish => "Enter/Ctrl+S confirmar respuesta  ·  Esc volver",
            Language::French => "Entrée/Ctrl+S confirmer  ·  Échap retour",
            Language::German => "Enter/Ctrl+S bestätigen  ·  Esc zurück",
            Language::Japanese => "Enter/Ctrl+S 確定  ·  Esc 戻る",
        },
        Key::DialogQuestionMultiHint => match lang {
            Language::English => "Space toggle  ·  Ctrl+S send  ·  Ctrl+O/+X files  ·  Esc",
            Language::Spanish => "Espacio marcar  ·  Ctrl+S enviar  ·  Ctrl+O/+X adjuntos  ·  Esc",
            Language::French => "Espace cocher  ·  Ctrl+S envoyer  ·  Ctrl+O/+X fichiers  ·  Échap",
            Language::German => "Leertaste wählen  ·  Ctrl+S senden  ·  Ctrl+O/+X Dateien  ·  Esc",
            Language::Japanese => "Space 切替  ·  Ctrl+S 送信  ·  Ctrl+O/+X 添付  ·  Esc",
        },
        Key::DialogQuestionSingleHint => match lang {
            Language::English => "1-9/Enter select  ·  Ctrl+O/+X files  ·  Ctrl+S send  ·  Esc",
            Language::Spanish => {
                "1-9/Enter elegir  ·  Ctrl+O/+X adjuntos  ·  Ctrl+S enviar  ·  Esc"
            }
            Language::French => {
                "1-9/Entrée choisir  ·  Ctrl+O/+X fichiers  ·  Ctrl+S envoyer  ·  Échap"
            }
            Language::German => "1-9/Enter wählen  ·  Ctrl+O/+X Dateien  ·  Ctrl+S senden  ·  Esc",
            Language::Japanese => "1-9/Enter 選択  ·  Ctrl+O/+X 添付  ·  Ctrl+S 送信  ·  Esc",
        },
        Key::DialogAttachFilePrompt => match lang {
            Language::English => "Attach file path",
            Language::Spanish => "Adjuntar ruta de archivo",
            Language::French => "Joindre un chemin de fichier",
            Language::German => "Dateipfad anhängen",
            Language::Japanese => "ファイルパスを添付",
        },
        Key::DialogAttachFileHint => match lang {
            Language::English => "Enter attach path  ·  Esc cancel",
            Language::Spanish => "Enter adjuntar ruta  ·  Esc cancelar",
            Language::French => "Entrée joindre le chemin  ·  Échap annuler",
            Language::German => "Enter Pfad anhängen  ·  Esc abbrechen",
            Language::Japanese => "Enter パスを添付  ·  Esc キャンセル",
        },
        Key::DialogAttachments => match lang {
            Language::English => "Attachments",
            Language::Spanish => "Adjuntos",
            Language::French => "Pièces jointes",
            Language::German => "Anhänge",
            Language::Japanese => "添付ファイル",
        },
        Key::DialogPlanApproveBuild => match lang {
            Language::English => "Approve plan and start building",
            Language::Spanish => "Aprobar plan y empezar",
            Language::French => "Approuver le plan et démarrer",
            Language::German => "Plan genehmigen und starten",
            Language::Japanese => "計画を承認して実装を開始",
        },
        Key::DialogPlanApproveAutoAccept => match lang {
            Language::English => "Approve plan and auto-accept edits",
            Language::Spanish => "Aprobar y aceptar cambios auto.",
            Language::French => "Approuver et auto-accepter",
            Language::German => "Genehmigen & Edits annehmen",
            Language::Japanese => "承認して編集を自動許可",
        },
        Key::DialogPlanRevisePrompt => match lang {
            Language::English => "Revise plan with feedback",
            Language::Spanish => "Revisar plan con comentarios",
            Language::French => "Réviser le plan avec remarques",
            Language::German => "Plan mit Feedback überarbeiten",
            Language::Japanese => "フィードバックを添えて計画を修正",
        },
        Key::DialogPlanSendRevisionHint => match lang {
            Language::English => "Enter send revision  ·  Esc back",
            Language::Spanish => "Enter enviar revisión  ·  Esc volver",
            Language::French => "Entrée envoyer  ·  Échap retour",
            Language::German => "Enter senden  ·  Esc zurück",
            Language::Japanese => "Enter 修正を送信  ·  Esc 戻る",
        },
        Key::DialogPlanChoiceHint => match lang {
            Language::English => "1-3 or Enter choose  ·  Arrows move  ·  Esc dismiss",
            Language::Spanish => "1-3 o Enter elegir  ·  Flechas mover  ·  Esc cerrar",
            Language::French => "1-3 ou Entrée choisir  ·  Flèches bouger  ·  Échap fermer",
            Language::German => "1-3 oder Enter wählen  ·  Pfeile bewegen  ·  Esc schließen",
            Language::Japanese => "1-3 または Enter 選択  ·  矢印 移動  ·  Esc 閉じる",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{Key, Language, t};
    use std::collections::HashSet;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn five_distinct_languages_round_trip() {
        assert_eq!(Language::ALL.len(), 5);
        let mut codes = HashSet::new();
        for lang in Language::ALL {
            assert!(codes.insert(lang.code()));
            assert_eq!(Language::from_code(lang.code()), Some(lang));
            assert_eq!(Language::from_code(lang.english_name()), Some(lang));
            assert_eq!(Language::from_code(lang.native_name()), Some(lang));
        }
    }

    #[test]
    fn question_hints_fit_the_dialog_panel() {
        for lang in Language::ALL {
            for key in [Key::DialogQuestionMultiHint, Key::DialogQuestionSingleHint] {
                assert!(
                    UnicodeWidthStr::width(t(lang, key)) <= 74,
                    "{lang:?} {key:?} is too wide: {}",
                    t(lang, key)
                );
            }
        }
    }

    #[test]
    fn all_keys_have_non_empty_translations_in_every_language() {
        let keys = [
            Key::SettingsAccountsTitle,
            Key::SettingsProvidersTitle,
            Key::SettingsThemeTitle,
            Key::SettingsLanguageTitle,
            Key::SettingsKeybindingsTitle,
            Key::SettingsDefaultsTitle,
            Key::SettingsNodesTitle,
            Key::SettingsHintApply,
            Key::SettingsHintRebind,
            Key::SettingsHintNodes,
            Key::SettingsHintDefault,
            Key::SettingsFilter,
            Key::SettingsUnassigned,
            Key::SettingsActive,
            Key::SettingsDefault,
            Key::SettingsChecking,
            Key::SettingsNoPreferredAccount,
            Key::SettingsNoFederatedPeers,
            Key::SettingsOnline,
            Key::SettingsOffline,
            Key::SettingsAccountsHint,
            Key::SettingsJustNow,
            Key::SettingsSignedOut,
            Key::SidebarChats,
            Key::SidebarAccounts,
            Key::SidebarSettingsLink,
            Key::SidebarUsage,
            Key::SidebarNoChatsMatch,
            Key::SidebarNoMatchingChats,
            Key::HeaderChatToggle,
            Key::HeaderAddPaneHint,
            Key::HelpTitle,
            Key::HelpFooter,
            Key::DialogOtherCustomPrompt,
            Key::DialogPlanApproveBuild,
            Key::DialogPlanApproveAutoAccept,
        ];
        for lang in Language::ALL {
            for key in keys {
                assert!(!t(lang, key).is_empty(), "{lang:?} {key:?} is empty");
            }
        }
    }
}
