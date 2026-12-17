//! IP 可能绑定在无线接口、网桥或外部虚拟交换机上。只考虑本张网卡的路径。
use super::*;
use windows_sys::Win32::NetworkManagement::Ndis::{IfOperStatusUp, TUNNEL_TYPE_NONE};

/// None 表示接口没有可用的 IP 联网信息。门户登录等状态必须阻止修复。
pub(super) fn hint(index: u32) -> Option<Health> {
    let mut value = NL_NETWORK_CONNECTIVITY_HINT::default();
    if index == 0 || unsafe { GetNetworkConnectivityHintForInterface(index, &mut value) } != 0 {
        return None;
    }
    match value.ConnectivityLevel {
        NetworkConnectivityLevelHintInternetAccess => Some(Health::Internet),
        NetworkConnectivityLevelHintLocalAccess | NetworkConnectivityLevelHintNone => {
            Some(Health::Local)
        }
        NetworkConnectivityLevelHintConstrainedInternetAccess => Some(Health::Unknown),
        _ => None,
    }
}

fn related(wifi: &MIB_IF_ROW2, other: &MIB_IF_ROW2, links: &[MIB_IFSTACK_ROW]) -> bool {
    // HardwareInterface 是 InterfaceAndOperStatusFlags 的最低位。
    const IF_TYPE_BRIDGE: u32 = 209;
    if other.OperStatus != IfOperStatusUp
        || other.InterfaceAndOperStatusFlags._bitfield & 1 != 0
        || other.TunnelType != TUNNEL_TYPE_NONE
        || !matches!(
            other.Type,
            IF_TYPE_ETHERNET_CSMACD | IF_TYPE_PROP_VIRTUAL | IF_TYPE_BRIDGE
        )
    {
        return false;
    }
    // 网桥、虚拟交换机和过滤驱动可形成多层链路，不能依赖接口名称或地址始终相同。
    // 多个下层、循环、指向其他物理接口的链路都不用于修复。
    let mut current = other.InterfaceIndex;
    for _ in 0..links.len().min(64) {
        let mut lower = links.iter().filter(|link| {
            link.HigherLayerInterfaceIndex == current && link.LowerLayerInterfaceIndex != 0
        });
        let Some(edge) = lower.next() else { break };
        if lower.next().is_some() {
            return false;
        }
        current = edge.LowerLayerInterfaceIndex;
        if current == wifi.InterfaceIndex {
            return true;
        }
        if current == other.InterfaceIndex {
            return false;
        }
    }
    if current != other.InterfaceIndex {
        return false;
    }
    // 部分驱动不提供层级信息。仅在没有层级可查时，退回同一有效单播地址。
    let addr = &wifi.PhysicalAddress[..6];
    wifi.PhysicalAddressLength == 6
        && other.PhysicalAddressLength == 6
        && addr[0] & 1 == 0
        && addr != [0; 6]
        && addr == &other.PhysicalAddress[..6]
}

fn choose(
    index: u32,
    direct: Option<Health>,
    rows: &[MIB_IF_ROW2],
    routes: &[MIB_IPFORWARD_ROW2],
    links: &[MIB_IFSTACK_ROW],
    sample: impl Fn(u32) -> Option<Health>,
) -> (u32, Health) {
    let unknown = (index, Health::Unknown);
    let has_route = |i| {
        routes.iter().any(|r| {
            r.InterfaceIndex == i
                && !r.Loopback
                && r.DestinationPrefix.PrefixLength == 0
                && r.ValidLifetime != 0
        })
    };
    let Some(wifi) = rows.iter().find(|r| r.InterfaceIndex == index) else {
        return unknown;
    };
    // IPv4 和 IPv6 的默认路由若落在同一接口，只算一次。
    let mut choices = rows.iter().filter(|r| {
        has_route(r.InterfaceIndex) && (r.InterfaceIndex == index || related(wifi, r, links))
    });
    let Some(one) = choices.next() else {
        return unknown;
    };
    if let Some(second) = choices.next() {
        // 网桥和上层虚拟网卡可能同时持有 IPv6 路由。只接受能沿接口栈回溯到
        // 这张 Wi-Fi 的肯定联网提示。多条路径时，绝不能据此触发主动断开。
        return [one, second]
            .into_iter()
            .chain(choices)
            .map(|r| r.InterfaceIndex)
            .filter(|i| {
                *i != index
                    && links.iter().any(|l| {
                        l.HigherLayerInterfaceIndex == *i && l.LowerLayerInterfaceIndex != 0
                    })
            })
            .filter(|i| sample(*i) == Some(Health::Internet))
            .min()
            .map_or(unknown, |i| (i, Health::Internet));
    }
    let target = one.InterfaceIndex;
    let health = if target == index {
        direct
    } else {
        sample(target)
    };
    (target, health.unwrap_or(Health::Unknown))
}

pub(super) fn automatic(index: u32) -> (u32, Health) {
    let direct = hint(index);
    // 普通 Wi-Fi 可上网时一次系统调用即可。受限网络不借用其他接口绕过登录。
    if index == 0 || matches!(direct, Some(Health::Internet | Health::Unknown)) {
        return (index, direct.unwrap_or(Health::Unknown));
    }
    let mut interfaces = null_mut();
    let mut routes = null_mut();
    let unknown = (index, Health::Unknown);
    // SAFETY: 各表均由系统分配。按 NumEntries 借用变长数组，计算完后各释放一次。
    unsafe {
        if GetIfTable2Ex(MibIfTableNormalWithoutStatistics, &mut interfaces) != 0
            || interfaces.is_null()
        {
            return unknown;
        }
        if GetIpForwardTable2(AF_UNSPEC, &mut routes) != 0 || routes.is_null() {
            FreeMibTable(interfaces.cast());
            return unknown;
        }
        let table = slice::from_raw_parts(
            ptr::addr_of!((*interfaces).Table).cast::<MIB_IF_ROW2>(),
            (*interfaces).NumEntries as usize,
        );
        let rt = slice::from_raw_parts(
            ptr::addr_of!((*routes).Table).cast::<MIB_IPFORWARD_ROW2>(),
            (*routes).NumEntries as usize,
        );
        let mut stack = null_mut();
        let result = if GetIfStackTable(&mut stack) == 0 && !stack.is_null() {
            let links = slice::from_raw_parts(
                ptr::addr_of!((*stack).Table).cast::<MIB_IFSTACK_ROW>(),
                (*stack).NumEntries as usize,
            );
            let result = choose(index, direct, table, rt, links, hint);
            FreeMibTable(stack.cast());
            result
        } else {
            choose(index, direct, table, rt, &[], hint)
        };
        FreeMibTable(routes.cast());
        FreeMibTable(interfaces.cast());
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Health::*;
    fn nic(index: u32) -> MIB_IF_ROW2 {
        let mut row = MIB_IF_ROW2 {
            InterfaceIndex: index,
            Type: IF_TYPE_ETHERNET_CSMACD,
            PhysicalAddressLength: 6,
            OperStatus: IfOperStatusUp,
            ..Default::default()
        };
        row.PhysicalAddress[0] = 2;
        row
    }
    fn route(index: u32) -> MIB_IPFORWARD_ROW2 {
        MIB_IPFORWARD_ROW2 {
            InterfaceIndex: index,
            ValidLifetime: u32::MAX,
            ..Default::default()
        }
    }
    #[test]
    fn bridge_with_only_one_routed_virtual_interface_and_unrelated_ethernet() {
        let mut wired = nic(23);
        wired.PhysicalAddress[1] = 17;
        let rows = [nic(11), nic(6), nic(3), wired];
        let routes = [route(23), route(3), route(3)];
        for health in [Internet, Local, Unknown] {
            assert_eq!(
                choose(11, None, &rows, &routes, &[], |i| {
                    assert_eq!(i, 3);
                    Some(health)
                }),
                (3, health)
            );
        }
        assert_eq!(
            choose(
                11,
                Some(Local),
                &rows,
                &[route(11), route(23)],
                &[],
                |_| panic!()
            ),
            (11, Local)
        );
    }
    #[test]
    fn multiple_layers_may_confirm_internet_but_never_a_loss() {
        let rows = [nic(11), nic(6), nic(3)];
        let routes = [route(6), route(3), route(3)];
        let links = [
            MIB_IFSTACK_ROW {
                HigherLayerInterfaceIndex: 3,
                LowerLayerInterfaceIndex: 6,
            },
            MIB_IFSTACK_ROW {
                HigherLayerInterfaceIndex: 6,
                LowerLayerInterfaceIndex: 11,
            },
        ];
        assert_eq!(
            choose(11, None, &rows, &routes, &links, |_| Some(Internet)),
            (3, Internet)
        );
        assert_eq!(
            choose(11, None, &rows, &routes, &links, |_| Some(Local)),
            (11, Unknown)
        );
        assert_eq!(
            choose(11, None, &rows, &routes, &links, |i| if i == 6 {
                Some(Internet)
            } else {
                None
            }),
            (6, Internet)
        );
    }
    #[test]
    fn ambiguous_or_unrelated_paths_cannot_trigger_a_repair() {
        for routes in [vec![route(2), route(3)], vec![route(1), route(3)], vec![]] {
            assert_eq!(
                choose(
                    1,
                    Some(Local),
                    &[nic(1), nic(2), nic(3)],
                    &routes,
                    &[],
                    |_| panic!()
                ),
                (1, Unknown)
            );
        }
        for i in 0..6 {
            let mut other = nic(2);
            match i {
                0 => other.PhysicalAddress[1] = 10,
                1 => other.InterfaceAndOperStatusFlags._bitfield = 1,
                2 => other.OperStatus = 2,
                3 => other.Type = IF_TYPE_TUNNEL,
                4 => other.PhysicalAddressLength = 0,
                _ => other.Type = IF_TYPE_IEEE80211,
            }
            assert_eq!(
                choose(1, None, &[nic(1), other], &[route(2)], &[], |_| panic!()),
                (1, Unknown)
            );
        }
        let mut empty = nic(4);
        empty.PhysicalAddress = [0; 32];
        assert!(!related(&empty, &empty, &[]));
    }

    #[test]
    fn follows_multiple_filter_layers_even_with_different_addresses() {
        let mut upper = nic(3);
        upper.PhysicalAddress[4] = 17;
        let link = |high, low| MIB_IFSTACK_ROW {
            HigherLayerInterfaceIndex: high,
            LowerLayerInterfaceIndex: low,
        };
        let links = [
            link(3, 24),
            link(24, 5),
            link(5, 6),
            link(6, 32),
            link(32, 11),
        ];
        let rows = [upper, nic(11), nic(6)];
        assert_eq!(
            choose(11, None, &rows, &[route(3)], &links, |_| Some(Internet)),
            (3, Internet)
        );
        for path in [
            vec![link(3, 4), link(4, 3)],
            vec![link(3, 11), link(3, 23)],
            vec![link(3, 23)],
        ] {
            assert!(!related(&nic(11), &nic(3), &path));
        }
    }
}
