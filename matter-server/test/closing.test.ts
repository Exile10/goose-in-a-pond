/**
 * What the controller reports when it stops. Runs matter.js's own nodes, because the false "device
 * left" alert came from what matter.js emits while it closes, which a hand-made fake would only guess
 * at. The node is never started, so nothing here touches the network.
 */

import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

import {
  ClientNode,
  Environment,
  FabricIndex,
  LogLevel,
  Logger,
  NodeId,
  ServerNode,
} from "@matter/main";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { Controller, type ControllerEvents } from "../src/controller.js";
import { onLog, type LogRecord } from "../src/log.js";

// matter.js complains that the paired device's fabric does not exist, which is true and beside the point.
Logger.level = LogLevel.FATAL;

let storage: string;
let node: ServerNode;
let controller: Controller;
let removed: string[];
let availability: { deviceId: string; online: boolean }[];
let logged: LogRecord[];

const events: ControllerEvents = {
  deviceAdded: () => {},
  deviceUpdated: () => {},
  deviceRemoved: deviceId => removed.push(deviceId),
  availabilityChanged: (deviceId, online) => availability.push({ deviceId, online }),
  reading: () => {},
  deviceState: () => {},
};

/** A paired device, as matter.js holds one it has loaded from the fabric store. */
async function pair(nodeId: number): Promise<ClientNode> {
  const peer = new ClientNode({ id: `peer${nodeId}`, owner: node });
  peer.construction.start();
  await peer.construction.ready;
  node.peers.add(peer);
  await peer.set({
    commissioning: { peerAddress: { fabricIndex: FabricIndex(1), nodeId: NodeId(nodeId) } },
  });
  return peer;
}

function goOffline(peer: ClientNode): void {
  // The context is for matter.js's own listeners; the controller's ignores it.
  peer.lifecycle.offline.emit(undefined as never);
}

function closingRecords(): LogRecord[] {
  return logged.filter(record => record.kind === "closing_peers_not_reported");
}

beforeEach(async () => {
  removed = [];
  availability = [];
  logged = [];
  onLog(record => logged.push(record));

  storage = await mkdtemp(join(tmpdir(), "giap-closing-"));
  Environment.default.vars.set("storage.path", storage);
  node = await ServerNode.create({ id: "closing-test" });
  // What `start` leaves behind, without going on the network.
  node.lifecycle.targetState = "online";
});

afterEach(async () => {
  onLog(undefined);
  await node.close();
  await rm(storage, { recursive: true, force: true });
});

describe("a controller that stops", () => {
  it("reports none of its devices as removed, and says so once", async () => {
    await pair(2);
    await pair(3);
    controller = Controller.attach(node, events);

    await controller.close();

    // matter.js did drop both, which is what used to be reported.
    expect(node.peers.size).toBe(0);
    expect(removed).toEqual([]);
    expect(closingRecords()).toHaveLength(1);
  });

  it("does not report a device as offline when the close drops its session", async () => {
    const lock = await pair(2);
    controller = Controller.attach(node, events);

    const closed = controller.close();
    goOffline(lock);
    await closed;

    expect(availability).toEqual([]);
  });

  it("stays quiet when matter.js closes the node by itself", async () => {
    // Its signal handler and its crash handler both close the node without asking the controller.
    await pair(2);
    controller = Controller.attach(node, events);

    await node.close();

    expect(node.peers.size).toBe(0);
    expect(removed).toEqual([]);
  });
});

describe("a controller that is running", () => {
  it("reports a device that is removed, also as the first thing after a start", async () => {
    const lock = await pair(2);
    await pair(3);
    controller = Controller.attach(node, events);

    await lock.delete();

    expect(removed).toEqual(["matter-2"]);
    expect(closingRecords()).toEqual([]);
  });

  it("reports a device it was asked to remove", async () => {
    // The Pond knows it asked, so it is the Pond that stays silent about this one.
    await pair(2);
    controller = Controller.attach(node, events);

    await controller.decommission("matter-2");

    expect(removed).toEqual(["matter-2"]);
  });

  it("reports a device that goes offline", async () => {
    const lock = await pair(2);
    controller = Controller.attach(node, events);

    goOffline(lock);

    expect(availability).toEqual([{ deviceId: "matter-2", online: false }]);
  });
});
