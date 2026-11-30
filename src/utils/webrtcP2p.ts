import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { api } from "../api";

const ICE_SERVERS: RTCIceServer[] = [
  { urls: "stun:stun.l.google.com:19302" },
  { urls: "stun:stun1.l.google.com:19302" },
  { urls: "stun:stun.cloudflare.com:3478" },
];

let activePc: RTCPeerConnection | null = null;
let activeDc: RTCDataChannel | null = null;
let sessionToken = 0;
let activeChannelToken = 0;
let txQueue: Promise<void> = Promise.resolve();
let rxQueue: Promise<void> = Promise.resolve();
let txListenerUnlisten: UnlistenFn | null = null;
let byeListenerUnlisten: UnlistenFn | null = null;

let currentRoleHost = false;
let currentRoomCode = "";
let wasConnectedInSession = false;
let cleanByeReceived = false;
let reconnectingInFlight = false;
const seenSignalIds: string[] = [];

function waitForIceGathering(
  pc: RTCPeerConnection,
  token: number,
  timeoutMs = 3400
): Promise<void> {
  if (pc.iceGatheringState === "complete") {
    return Promise.resolve();
  }
  return new Promise((resolve) => {
    let settled = false;
    let candidateTimer: number | null = null;

    const finish = () => {
      if (settled) return;
      settled = true;
      pc.removeEventListener("icegatheringstatechange", onState);
      pc.removeEventListener("icecandidate", onCand);
      window.clearTimeout(hardTimer);
      if (candidateTimer !== null) window.clearTimeout(candidateTimer);
      resolve();
    };

    const onState = () => {
      if (sessionToken !== token || pc.iceGatheringState === "complete") {
        finish();
      }
    };

    const onCand = (ev: RTCPeerConnectionIceEvent) => {
      if (sessionToken !== token) {
        finish();
        return;
      }
      if (!ev.candidate) {
        finish();
      } else if (candidateTimer === null) {
        candidateTimer = window.setTimeout(finish, 1100);
      }
    };

    const hardTimer = window.setTimeout(finish, timeoutMs);
    pc.addEventListener("icegatheringstatechange", onState);
    pc.addEventListener("icecandidate", onCand);
  });
}

function teardownSocketsOnly(): void {
  activeChannelToken += 1;
  txQueue = Promise.resolve();
  rxQueue = Promise.resolve();
  if (activeDc) {
    try {
      activeDc.onopen = null;
      activeDc.onmessage = null;
      activeDc.onclose = null;
      activeDc.onerror = null;
      activeDc.close();
    } catch {
      // ignore close errors
    }
    activeDc = null;
  }
  if (activePc) {
    try {
      activePc.ondatachannel = null;
      activePc.onconnectionstatechange = null;
      activePc.close();
    } catch {
      // ignore close errors
    }
    activePc = null;
  }
}

export function stopWebrtcTransport(): void {
  sessionToken += 1;
  wasConnectedInSession = false;
  cleanByeReceived = false;
  reconnectingInFlight = false;
  teardownSocketsOnly();
}

export async function initWebrtcTxListener(): Promise<UnlistenFn> {
  if (!byeListenerUnlisten) {
    byeListenerUnlisten = await listen("p2p-clean-bye", () => {
      cleanByeReceived = true;
    });
  }
  if (txListenerUnlisten) {
    return txListenerUnlisten;
  }
  const unlisten = await listen<number[]>("p2p-webrtc-tx", (ev) => {
    const payload = ev.payload;
    const expectedChanToken = activeChannelToken;
    txQueue = txQueue.then(async () => {
      const dc = activeDc;
      if (
        activeChannelToken !== expectedChanToken ||
        !dc ||
        dc.readyState !== "open"
      ) {
        return;
      }
      // Strict FIFO backpressure so chunks NEVER overtake each other on tx_seq/rx_seq
      while (
        activeChannelToken === expectedChanToken &&
        dc.readyState === "open" &&
        dc.bufferedAmount > 256 * 1024
      ) {
        await new Promise((r) => setTimeout(r, 15));
      }
      if (
        activeChannelToken === expectedChanToken &&
        dc.readyState === "open"
      ) {
        try {
          dc.send(new Uint8Array(payload));
        } catch {
          // Handled by onclose/onerror
        }
      }
    });
  });
  txListenerUnlisten = unlisten;
  return () => {
    unlisten();
    txListenerUnlisten = null;
    if (byeListenerUnlisten) {
      byeListenerUnlisten();
      byeListenerUnlisten = null;
    }
  };
}

async function triggerAutoReconnect(token: number): Promise<void> {
  if (sessionToken !== token || reconnectingInFlight) return;
  if (cleanByeReceived || !wasConnectedInSession || !currentRoomCode) {
    if (cleanByeReceived) {
      void api.p2pWebrtcClosed();
    }
    return;
  }

  reconnectingInFlight = true;
  teardownSocketsOnly();
  await api.p2pMarkReconnecting();

  const roomCode = currentRoomCode;
  const iAmHost = currentRoleHost;

  for (let attempt = 1; attempt <= 3; attempt += 1) {
    if (sessionToken !== token) {
      reconnectingInFlight = false;
      return;
    }
    try {
      const established = await establishSingleAttempt(
        iAmHost,
        roomCode,
        token,
        iAmHost ? 7000 : 8500
      );
      if (established && sessionToken === token) {
        reconnectingInFlight = false;
        return;
      }
    } catch {
      // Retry next attempt
    }
    await new Promise((r) => setTimeout(r, 900));
  }

  if (sessionToken === token) {
    wasConnectedInSession = false;
    reconnectingInFlight = false;
    teardownSocketsOnly();
    await api.p2pWebrtcDropFallback(
      iAmHost,
      `Conexão perdida na sala ${roomCode}. Deseja tentar se reconectar na mesma sala?`
    );
  }
}

function wireDataChannel(
  pc: RTCPeerConnection,
  dc: RTCDataChannel,
  iAmHost: boolean,
  roomCode: string,
  token: number,
  onOpenCallback?: () => void
): void {
  activeDc = dc;
  dc.binaryType = "arraybuffer";

  dc.onopen = async () => {
    if (sessionToken !== token) return;
    wasConnectedInSession = true;
    cleanByeReceived = false;
    onOpenCallback?.();
    try {
      const helloBytes = await api.p2pWebrtcChannelOpen(iAmHost, roomCode);
      if (sessionToken === token && dc.readyState === "open") {
        dc.send(new Uint8Array(helloBytes));
      }
    } catch (e) {
      if (sessionToken === token) {
        await api.p2pWebrtcSetError(String(e));
      }
    }
  };

  dc.onmessage = (ev) => {
    if (sessionToken !== token) return;
    rxQueue = rxQueue.then(async () => {
      if (sessionToken !== token) return;
      try {
        let bytes: number[];
        if (ev.data instanceof ArrayBuffer) {
          bytes = Array.from(new Uint8Array(ev.data));
        } else if (ev.data instanceof Blob) {
          const buf = await ev.data.arrayBuffer();
          bytes = Array.from(new Uint8Array(buf));
        } else {
          return;
        }
        await api.p2pWebrtcRecvPacket(bytes);
      } catch (err) {
        if (sessionToken === token) {
          await api.p2pWebrtcSetError(String(err));
          stopWebrtcTransport();
        }
      }
    });
  };

  dc.onclose = () => {
    if (sessionToken !== token) return;
    if (cleanByeReceived) {
      stopWebrtcTransport();
      void api.p2pWebrtcClosed();
      return;
    }
    if (wasConnectedInSession) {
      void triggerAutoReconnect(token);
    } else {
      teardownSocketsOnly();
      void api.p2pWebrtcClosed();
    }
  };

  dc.onerror = () => {
    if (sessionToken !== token) return;
    if (wasConnectedInSession && !cleanByeReceived) {
      void triggerAutoReconnect(token);
      return;
    }
    void api.p2pWebrtcSetError(
      "Conexão WebRTC P2P interrompida. Verifique a internet ou use a aba Rede Local / VPN."
    );
    stopWebrtcTransport();
  };

  pc.onconnectionstatechange = () => {
    if (sessionToken !== token) return;
    if (pc.connectionState === "failed") {
      if (wasConnectedInSession && !cleanByeReceived) {
        void triggerAutoReconnect(token);
      } else {
        void api.p2pWebrtcSetError(
          "Não foi possível estabelecer túnel direto pela internet (NAT restrito). Tente novamente ou use a aba Rede Local / VPN."
        );
        stopWebrtcTransport();
      }
    }
  };
}

async function establishSingleAttempt(
  iAmHost: boolean,
  roomCode: string,
  token: number,
  timeoutMs: number
): Promise<boolean> {
  if (iAmHost) {
    const pc = new RTCPeerConnection({ iceServers: ICE_SERVERS });
    activePc = pc;
    const dc = pc.createDataChannel("lockpad-p2p", { ordered: true });
    let opened = false;
    wireDataChannel(pc, dc, true, roomCode, token, () => {
      opened = true;
    });

    const offer = await pc.createOffer();
    if (sessionToken !== token) return false;
    await pc.setLocalDescription(offer);
    await waitForIceGathering(pc, token);
    if (sessionToken !== token || !pc.localDescription) return false;

    await api.p2pSignalPost(
      roomCode,
      "host-offer",
      JSON.stringify(pc.localDescription)
    );

    const deadline = Date.now() + timeoutMs;
    while (sessionToken === token && Date.now() < deadline) {
      if (opened || dc.readyState === "open") return true;
      try {
        const res = await api.p2pSignalPoll(roomCode, "guest-answer", seenSignalIds);
        if (sessionToken !== token) return false;
        if (res) {
          seenSignalIds.push(res.id);
          const ans = JSON.parse(res.payload_json) as RTCSessionDescriptionInit;
          if (!pc.currentRemoteDescription) {
            await pc.setRemoteDescription(ans);
          }
        }
      } catch {
        // transient
      }
      await new Promise((r) => setTimeout(r, 900));
    }
    return opened || dc.readyState === "open";
  } else {
    // Give host a moment to post a fresh offer when auto-reconnecting
    await new Promise((r) => setTimeout(r, 1200));
    const deadline = Date.now() + timeoutMs;
    let offerDesc: RTCSessionDescriptionInit | null = null;
    while (sessionToken === token && Date.now() < deadline) {
      try {
        const res = await api.p2pSignalPoll(roomCode, "host-offer", seenSignalIds);
        if (sessionToken !== token) return false;
        if (res) {
          seenSignalIds.push(res.id);
          offerDesc = JSON.parse(res.payload_json) as RTCSessionDescriptionInit;
          break;
        }
      } catch {
        // transient
      }
      await new Promise((r) => setTimeout(r, 900));
    }
    if (!offerDesc || sessionToken !== token) return false;

    const pc = new RTCPeerConnection({ iceServers: ICE_SERVERS });
    activePc = pc;
    let opened = false;
    pc.ondatachannel = (ev) => {
      if (sessionToken !== token) return;
      wireDataChannel(pc, ev.channel, false, roomCode, token, () => {
        opened = true;
      });
    };

    await pc.setRemoteDescription(offerDesc);
    if (sessionToken !== token) return false;
    const answer = await pc.createAnswer();
    if (sessionToken !== token) return false;
    await pc.setLocalDescription(answer);
    await waitForIceGathering(pc, token);
    if (sessionToken !== token || !pc.localDescription) return false;

    await api.p2pSignalPost(
      roomCode,
      "guest-answer",
      JSON.stringify(pc.localDescription)
    );

    const openDeadline = Date.now() + 6000;
    while (sessionToken === token && Date.now() < openDeadline) {
      if (opened || activeDc?.readyState === "open") return true;
      await new Promise((r) => setTimeout(r, 200));
    }
    return opened || activeDc?.readyState === "open";
  }
}

export async function startOnlineHostRoom(
  deviceName?: string,
  existingRoom?: string
): Promise<void> {
  stopWebrtcTransport();
  const token = sessionToken;
  seenSignalIds.length = 0;
  currentRoleHost = true;
  await initWebrtcTxListener();

  const snap = await api.p2pStartOnlineHost(deviceName, existingRoom);
  if (sessionToken !== token) return;
  const roomCode = snap.pairing_code;
  currentRoomCode = roomCode;

  const pc = new RTCPeerConnection({ iceServers: ICE_SERVERS });
  activePc = pc;
  const dc = pc.createDataChannel("lockpad-p2p", { ordered: true });
  wireDataChannel(pc, dc, true, roomCode, token);

  const offer = await pc.createOffer();
  if (sessionToken !== token) return;
  await pc.setLocalDescription(offer);
  await waitForIceGathering(pc, token);
  if (sessionToken !== token || !pc.localDescription) return;

  await api.p2pSignalPost(
    roomCode,
    "host-offer",
    JSON.stringify(pc.localDescription)
  );

  // Poll silently in background while waiting for guest answer
  const pollLoop = async () => {
    while (sessionToken === token) {
      if (dc.readyState === "open" || pc.connectionState === "connected") {
        return;
      }
      try {
        const res = await api.p2pSignalPoll(roomCode, "guest-answer", seenSignalIds);
        if (sessionToken !== token) return;
        if (res) {
          seenSignalIds.push(res.id);
          const ans = JSON.parse(res.payload_json) as RTCSessionDescriptionInit;
          if (!pc.currentRemoteDescription) {
            await pc.setRemoteDescription(ans);
          }
        }
      } catch {
        // Transient network hiccup; keep polling while room stays open
      }
      await new Promise((r) => setTimeout(r, 1400));
    }
  };
  void pollLoop();
}

export async function joinOnlineRoom(
  roomCode: string,
  deviceName?: string
): Promise<void> {
  stopWebrtcTransport();
  const token = sessionToken;
  seenSignalIds.length = 0;
  currentRoleHost = false;
  await initWebrtcTxListener();

  const cleanCode = roomCode.trim().toUpperCase();
  currentRoomCode = cleanCode;
  await api.p2pStartOnlineConnect(cleanCode, deviceName);
  if (sessionToken !== token) return;

  let offerDesc: RTCSessionDescriptionInit | null = null;
  const deadline = Date.now() + 30000;

  while (sessionToken === token && Date.now() < deadline) {
    try {
      const res = await api.p2pSignalPoll(cleanCode, "host-offer", seenSignalIds);
      if (sessionToken !== token) return;
      if (res) {
        seenSignalIds.push(res.id);
        offerDesc = JSON.parse(res.payload_json) as RTCSessionDescriptionInit;
        break;
      }
    } catch (err) {
      if (sessionToken !== token) return;
      await api.p2pWebrtcDropFallback(false, String(err));
      return;
    }
    await new Promise((r) => setTimeout(r, 1100));
  }

  if (sessionToken !== token) return;
  if (!offerDesc) {
    await api.p2pWebrtcDropFallback(
      false,
      "Sala não encontrada ou expirada. Deseja tentar se reconectar à mesma sala?"
    );
    return;
  }

  const pc = new RTCPeerConnection({ iceServers: ICE_SERVERS });
  activePc = pc;
  pc.ondatachannel = (ev) => {
    if (sessionToken !== token) return;
    wireDataChannel(pc, ev.channel, false, cleanCode, token);
  };

  try {
    await pc.setRemoteDescription(offerDesc);
    if (sessionToken !== token) return;

    const answer = await pc.createAnswer();
    if (sessionToken !== token) return;
    await pc.setLocalDescription(answer);
    await waitForIceGathering(pc, token);
    if (sessionToken !== token || !pc.localDescription) return;

    await api.p2pSignalPost(
      cleanCode,
      "guest-answer",
      JSON.stringify(pc.localDescription)
    );
  } catch (err) {
    if (sessionToken === token) {
      await api.p2pWebrtcDropFallback(false, String(err));
      stopWebrtcTransport();
    }
  }
}
