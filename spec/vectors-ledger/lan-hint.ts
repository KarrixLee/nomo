// The host list the sealed LAN hint advertises, from an interface table. Mirrors src/core/lan-listener.test.ts
// ("lanHostAddresses").
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import { lanHostAddresses } from "../../src/core/lan-listener";

type Table = Parameters<typeof lanHostAddresses>[0];

const family: LedgerFamily = {
  source: "src/core/lan-listener.ts (lanHostAddresses)",
  note: "input.interfaces is os.networkInterfaces()'s shape; interface ORDER is the object's key order (it decides the output order within each family).",
  rows: () => {
    const rows: LedgerRow[] = [];
    const add = (name: string, interfaces: Table) => rows.push({ name: `lanHostAddresses ${name}`, input: { interfaces }, expected: lanHostAddresses(interfaces) });
    add("IPv4 first then IPv6, loopback/link-local/duplicates dropped", {
      lo0: [{ address: "127.0.0.1", family: "IPv4", internal: true }, { address: "::1", family: "IPv6", internal: true }],
      en0: [{ address: "192.168.1.42", family: "IPv4", internal: false }, { address: "fe80::1c2d", family: "IPv6", internal: false }, { address: "fd00::abcd", family: "IPv6", internal: false }],
      en1: [{ address: "169.254.10.1", family: "IPv4", internal: false }, { address: "192.168.1.42", family: "IPv4", internal: false }, { address: "10.0.0.7", family: "IPv4", internal: false }],
    });
    add("numeric family code 6", { en0: [{ address: "2001:db8::1", family: 6, internal: false }] });
    add("unspecified and upper-case link-local IPv6 dropped", { en0: [{ address: "::", family: "IPv6", internal: false }, { address: "FE80::1", family: "IPv6", internal: false }, { address: "2001:db8::2", family: "IPv6", internal: false }] });
    add("empty address skipped", { en0: [{ address: "", family: "IPv4", internal: false }, { family: "IPv4", internal: false }, { address: "10.1.2.3", family: "IPv4" }] });
    add("empty machine", {});
    add("interface with null entries", { en0: null } as unknown as Table);
    return rows;
  },
};
export default family;
