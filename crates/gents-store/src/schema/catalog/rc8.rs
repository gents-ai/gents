use super::BaselineCollection;
use schema::CollectionVersion;

pub(crate) struct Upgrade {
    pub name: &'static str,
    pub root: &'static str,
    pub successor: &'static str,
    pub fresh: &'static str,
    pub fields: &'static [(&'static str, &'static str)],
}

pub(crate) const UPGRADES: &[Upgrade] = &[
    Upgrade {
        name: "AgentRequest",
        root: "bafyreihyjxd4vjbgx37ropfsnpmfwmzi27z6f5ha3ktne5elqbaiubw2be",
        successor: "bafyreidne5l3zzevfvxbla4doxej53qqylinwn7stiizr6kc34tk3ywmsq",
        fresh: "bafyreignt44fglqvpzcwwt4jrtwk5gq2n4b2gyompykibowd6zqi5jjxoi",
        fields: &[("max_turns", "Int"), ("end_reason", "String")],
    },
    Upgrade {
        name: "ClientAuthoredSubmission",
        root: "bafyreie3kebs27l3eio7u562wzpzzinakk2ygkdaqsckh4pq2i546eldpy",
        successor: "bafyreie5pveewvtxy2zq2hsp2nhrygujdmfddqpveysnshctts3ei7e4xu",
        fresh: "bafyreiagn3kignaaf5yakb4pg35hgvdyjffrmlcjitbmuhuhque655goqa",
        fields: &[("withdrawn", "String")],
    },
    Upgrade {
        name: "Page",
        root: "bafyreicyaff4kvh2ctqgovs4s4kn2zwvbmtnpyoivm3xz5uvpfspagajfe",
        successor: "bafyreia4yeyjmcc23idxovvhfqb6yyyssigabtcaknl233fmgyegrhwvji",
        fresh: "bafyreibldpjwkvfrthgbgzpfdy6nxr5huhf2ojkaphga3wufmlxzrwcrby",
        fields: &[("capabilities", "[String]")],
    },
    Upgrade {
        name: "InferenceCall",
        root: "bafyreidofvvku6nxxn6w7f63kke4hmtewyrhyyle556qrvhohjwqxiemp4",
        successor: "bafyreif2dkdgjlk7cvlx5x4oukaqcsyaupul5flhasdridsihnyxnxl2di",
        fresh: "bafyreifma3rsfjgt7zhmuuatky7a5mr6fsoq4xpgcugfewdlrgbiuij3iy",
        fields: &[
            ("http_status", "Int"),
            ("bytes_received", "Int"),
            ("last_sse_event", "String"),
            ("finish_reason", "String"),
        ],
    },
    Upgrade {
        name: "InferenceProfile",
        root: "bafyreihf2nd2d2cgfnnrmpfoxg26k3rnwx3zseau6kchgrnlh7dsbpwudy",
        successor: "bafyreigeyqubgihlhfb22rcuq3cct7gn26dxdp3kxi3ncn4btl42gvek74",
        fresh: "bafyreic2cgbr5xiym6tos47wtd7gw6zu5nncu4c4redeko7cnqqexzhhwq",
        fields: &[("notify_on_switch", "Boolean")],
    },
];

pub(super) fn matches(entry: &BaselineCollection<'_>, versions: &[&CollectionVersion]) -> bool {
    if let [only] = versions {
        return only.is_active
            && only.previous_version.is_none()
            && only.policy_cid.is_none()
            && entry
                .expected_version
                .and_then(|pin| retained(entry.name, pin))
                == Some((only.version_id.as_str(), only.collection_id.as_str()));
    }
    let Some(step) = UPGRADES.iter().find(|step| {
        step.name == entry.name
            && entry.expected_version == Some(step.fresh)
            && entry.expected_collection_id == Some(step.fresh)
    }) else {
        return false;
    };
    versions.len() == 2
        && versions.iter().all(|v| v.collection_id == step.root)
        && versions
            .iter()
            .any(|v| v.version_id == step.root && !v.is_active && v.previous_version.is_none())
        && versions.iter().any(|v| {
            v.version_id == step.successor
                && v.is_active
                && v.previous_version
                    .as_ref()
                    .is_some_and(|p| p.source_collection_id == step.root && p.transform.is_none())
        })
}

const RETAINED: &[(&str, &str, &str, &str)] = &[
    (
        "NodeDirectoryEntry",
        "bafyreiek7vwjnxvc2uld6shmxtumm7spigmgtc3ifzojom2xc5mr44rmam",
        "bafyreig5c5e56nzpihh44ouahzyhnu76qihzwmde6z77yahlk4cyurqppu",
        "bafyreig5c5e56nzpihh44ouahzyhnu76qihzwmde6z77yahlk4cyurqppu",
    ),
    (
        "SourceFile",
        "bafyreih2p7g4qfou5r3ua2oop4dcdgluwkzxni6oncziicmds4b3zmgdcy",
        "bafyreibuje6ncpuznzl67qydeuhvuxariouolngdjz6njb2egllxlh6lhq",
        "bafyreif2b74yzzxabwtfpwt3ystbeobidbwxzphqn5swvwyazqulhhqu2u",
    ),
    (
        "SourceReceipt",
        "bafyreif5csswplylhab4d5z7ffwdmcxuptfcwjaf6s7oidax4hyzevcjca",
        "bafyreia4nsbdykglxxnd6gvla66ctuswscuyjwamijej7yortllujs2q2u",
        "bafyreiajqtcu263xlvnh7zxgep6nya5q6zo2othroctaqdof3luvznnliy",
    ),
    (
        "GoalStopPolicy",
        "bafyreife4k27hat6zoiunpnk3wx5p4la2b57xhk4qyedvmijh5cdxji54i",
        "bafyreiaxohevmdyok5ex2tphp2zrl6xerldb34gbysazplutdhhqipkbji",
        "bafyreibujss3zh6b2sb6x2ncx4nzczzcmkbkdgnewhghy73bcdgsog4jkq",
    ),
    (
        "ToolFileContent",
        "bafyreiamzlidt3kwg2z5ybmnqx4nbgjk7bgczjxz5uvsu5zq5pry2di23q",
        "bafyreibqziwhiq4dxkeqfeokkt22yajmnimxegww4lbr3r7k57b6dvetby",
        "bafyreibqziwhiq4dxkeqfeokkt22yajmnimxegww4lbr3r7k57b6dvetby",
    ),
    (
        "CommandTaskRun",
        "bafyreifw3ep4urbg4qugvvwviuo7tqi6jmkqruljrhhw5awucfkrzovdta",
        "bafyreid4cqyv3dbdsql3mlii4ktpy7e7buvl3pkpjwsnzlywkr6tlxsqz4",
        "bafyreig5uku33kiteoty6e4l6h6jiy3n6qhcmvmbmhzg6kv6n3nyappky4",
    ),
    (
        "PeerRegistry",
        "bafyreiaxofivqr2taibki3xu7yo7ginfa4qsxju5yjbp4iydrvrbtstbqy",
        "bafyreihnmzcnyf7lj7lbt4ptxfljxnpxojpp576a45nzdlm4fzrdcyv6du",
        "bafyreihnmzcnyf7lj7lbt4ptxfljxnpxojpp576a45nzdlm4fzrdcyv6du",
    ),
    (
        "Network",
        "bafyreibmj4wzzbxgoht3wu74hzph773smoac4ev3a5cryumig7lyu2ag6m",
        "bafyreighwrxb6enx4wppybg6qycvrikw3ph3zelexnzcnyujgpykpkl6pi",
        "bafyreighwrxb6enx4wppybg6qycvrikw3ph3zelexnzcnyujgpykpkl6pi",
    ),
    (
        "NetworkEnrollmentRequest",
        "bafyreidozqkb37ykvfrvc5kt4txzwe54il477btylf7bieokkv3mx6y6q4",
        "bafyreiev25psqm67ursfg44ep6k372uiwosc5oaeoif7ee5ivx5ffh6bva",
        "bafyreiev25psqm67ursfg44ep6k372uiwosc5oaeoif7ee5ivx5ffh6bva",
    ),
    (
        "NetworkEnrollmentDecision",
        "bafyreia7qfh57cclnaau6hfernilr555gpwmixjo2ckaid6hcm2ilzqclu",
        "bafyreieqahqqqvi77yey6r3eid4ty6cqvgkxfhqbypevzv7ilwfen4ddei",
        "bafyreieqahqqqvi77yey6r3eid4ty6cqvgkxfhqbypevzv7ilwfen4ddei",
    ),
    (
        "NetworkAuthorizationRevision",
        "bafyreiaqywe225yckdvcwp4lcf3g5hdjx6zszfl3dcl4bct2q4geivumei",
        "bafyreibtaeps6zxd2yevzupldqzx3vrkyewbh6sznw6a5jd4gof6zlooxq",
        "bafyreibtaeps6zxd2yevzupldqzx3vrkyewbh6sznw6a5jd4gof6zlooxq",
    ),
    (
        "NetworkEnrollmentRouteReceipt",
        "bafyreiccrtgxpp47wtcugqvr37ltdoagn6y2bfangsjjf25wapibz5cv6u",
        "bafyreig57ppv4lopetaeqydp63l6qaml7sd55unyrsdxlmrriyuq3hxvza",
        "bafyreig57ppv4lopetaeqydp63l6qaml7sd55unyrsdxlmrriyuq3hxvza",
    ),
    (
        "EnrollmentRenewalIntent",
        "bafyreige2rejvlwafyuterfn4kbcouviv5r5fdigmzwdk35iwootn4qzwe",
        "bafyreihznvy32a6s7bgtt2nuozh5efbjopmpfubg72zekkcjs2iptiajsi",
        "bafyreihznvy32a6s7bgtt2nuozh5efbjopmpfubg72zekkcjs2iptiajsi",
    ),
    (
        "EnrollmentRenewalOffer",
        "bafyreicd6sqiycqxqmpxdxzvgqu2p536liewl72p22z7n4utbyxkalfftu",
        "bafyreidlbwgatphbdvmz2p7ngnxutzhreh6fftfi563yrep2nh3nupfyhi",
        "bafyreidlbwgatphbdvmz2p7ngnxutzhreh6fftfi563yrep2nh3nupfyhi",
    ),
    (
        "AgentMemory",
        "bafyreifdbtnoegidql7q5dehktuctygze33nhtgpnon5dpiwr3q4527e5i",
        "bafyreigddhnjzg5zcqstgildebnljfdmseuczwgkfxew3r7c3c435ki42i",
        "bafyreidnwwrzkvjmuvwii5y2nhfxag2btobgqysm7izq3lx7uu3vaodhu4",
    ),
    (
        "AgentMemoryProblem",
        "bafyreidb2cgarosjsi7azmsxeh2jkgga6w3zynp66rz2fs3pspaqqrqlpe",
        "bafyreig6sdpo2m4km3wtrpf2pknlb2hukcp5nbjlbai532gtxdfqbh6mli",
        "bafyreien2bfdirtfomudvkstwtndm4rueqvuohhs55fnhp3t5oorpjbkbe",
    ),
    (
        "AgentMemoryAttempt",
        "bafyreibz3vjekjsbbvogtzu2y4hgxtjiys7bdxan6yayy7ki4rgj75gh7e",
        "bafyreiazcmqv6w6ljp47e7nnormo5uwl4w4l7mh6ja5gxmnkx7ehtqjkwm",
        "bafyreidarsmyvxf2formw3qayhyspda3n6gsq6v4uepqackicwyholg33m",
    ),
    (
        "AgentMemoryOutcome",
        "bafyreiavjhup54gx2apzkhiye37e3mg6o3he45zsje4tthhabahag2waxe",
        "bafyreiald7cd7bhglzxhyptt3kdavu6vssklrjxl7l5rv2omdwbpnea4ra",
        "bafyreifcznsuyoiij3cwkz4v6w6pfjdmm3ccumyxyyyj73alofhdoadhby",
    ),
    (
        "AgentMemoryAlias",
        "bafyreidoltehq74jzdihiowpqdukzmihbyfj4ed2kgroyp7q266pmo5m6a",
        "bafyreibv4t4qw65piijk6rx257hcslmnm2xlgdp5b7shxudxqccxspcyam",
        "bafyreidluwg7dyccsrsfldkzne2zcv26b4cp24ufyr7htk6pntldkdzn7a",
    ),
    (
        "AgentMemoryAliasGuard",
        "bafyreihxfokyuyzow5lvhlsydso6zvdk3yxpcyhkf5wbs2aplgml57qxvi",
        "bafyreihpwhnkqxbnve6oztdmm6iwdbnhtmbzuwey7fdnte5nrsxx4x6rde",
        "bafyreieum6jpuojbjnqbytwey773agm7kiywr7gaoodc4zjct7ymg3k7qi",
    ),
];

pub(crate) fn retained(name: &str, fresh: &str) -> Option<(&'static str, &'static str)> {
    RETAINED
        .iter()
        .find(|p| p.0 == name && p.1 == fresh)
        .map(|p| (p.2, p.3))
}
