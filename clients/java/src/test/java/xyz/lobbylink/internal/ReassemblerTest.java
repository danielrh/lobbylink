package xyz.lobbylink.internal;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;

import org.junit.jupiter.api.Test;

class ReassemblerTest {
    private static byte[] push(Reassembler r, int msgId, int seq, int total, byte[] payload, double now)
            throws Exception {
        Framing.Frame f = Framing.parse(Framing.makeFrame(msgId, seq, total, payload, 0, payload.length));
        return r.push(f, now);
    }

    @Test
    void singleFrameMessage() throws Exception {
        Reassembler r = new Reassembler();
        assertArrayEquals("hi".getBytes(), push(r, 0, 0, 1, "hi".getBytes(), 0));
    }

    @Test
    void outOfOrderAndDuplicates() throws Exception {
        Reassembler r = new Reassembler();
        assertNull(push(r, 5, 2, 3, "c".getBytes(), 0));
        assertNull(push(r, 5, 0, 3, "a".getBytes(), 1));
        assertNull(push(r, 5, 0, 3, "X".getBytes(), 2)); // duplicate seq ignored
        assertArrayEquals("abc".getBytes(), push(r, 5, 1, 3, "b".getBytes(), 3));
    }

    @Test
    void interleavedMessages() throws Exception {
        Reassembler r = new Reassembler();
        assertNull(push(r, 1, 0, 2, "a".getBytes(), 0));
        assertNull(push(r, 2, 0, 2, "x".getBytes(), 0));
        assertArrayEquals("xy".getBytes(), push(r, 2, 1, 2, "y".getBytes(), 0));
        assertArrayEquals("ab".getBytes(), push(r, 1, 1, 2, "b".getBytes(), 0));
    }

    @Test
    void msgIdReuseWithNewGeometryRestarts() throws Exception {
        Reassembler r = new Reassembler();
        assertNull(push(r, 9, 0, 3, "a".getBytes(), 0));
        assertNull(push(r, 9, 0, 2, "x".getBytes(), 1)); // different total: fresh message
        assertArrayEquals("xy".getBytes(), push(r, 9, 1, 2, "y".getBytes(), 2));
    }

    @Test
    void incompleteTimesOut() throws Exception {
        Reassembler r = new Reassembler();
        assertNull(push(r, 3, 0, 2, "a".getBytes(), 0));
        // Past the 30 s window the half-built message is pruned, so the second
        // chunk starts a new (incomplete) entry...
        assertNull(push(r, 3, 1, 2, "b".getBytes(), 40_000));
        // ...which the next chunk completes.
        assertArrayEquals("ab".getBytes(), push(r, 3, 0, 2, "a".getBytes(), 40_001));
    }

    @Test
    void incompleteMessagesAreCapped() throws Exception {
        Reassembler r = new Reassembler();
        assertNull(push(r, 0, 0, 2, "a".getBytes(), 0));
        for (int id = 1; id < Reassembler.MAX_INFLIGHT_MESSAGES; id++) {
            assertNull(push(r, id, 0, 4096, "a".getBytes(), 0));
        }
        // A further new message is refused, not given 4096 more slots.
        assertNull(push(r, 1000, 0, 4096, "a".getBytes(), 0));
        assertEquals(Reassembler.MAX_INFLIGHT_MESSAGES, r.inflightCount());
        // A message under way still completes, and its place is free again.
        assertArrayEquals("ab".getBytes(), push(r, 0, 1, 2, "b".getBytes(), 0));
        assertArrayEquals("c".getBytes(), push(r, 1000, 0, 1, "c".getBytes(), 0));
    }

    @Test
    void bytesHeldAreCapped() throws Exception {
        Reassembler r = new Reassembler();
        byte[] chunk = new byte[60 * 1024];
        int fit = Framing.MAX_RELIABLE_MESSAGE / chunk.length;
        for (int seq = 0; seq < fit; seq++) {
            assertNull(push(r, 1, seq, 4096, chunk, 0));
        }
        assertEquals((long) fit * chunk.length, r.inflightBytes());
        // One chunk more than 16 MiB held drops the message it belongs to.
        assertNull(push(r, 1, fit, 4096, chunk, 0));
        assertEquals(0, r.inflightCount());
        assertEquals(0, r.inflightBytes());
    }

    @Test
    void timeoutsFreeTheirBytes() throws Exception {
        Reassembler r = new Reassembler();
        assertNull(push(r, 3, 0, 2, "abc".getBytes(), 0));
        assertEquals(3, r.inflightBytes());
        assertArrayEquals(new byte[0], push(r, 4, 0, 1, new byte[0], 40_000));
        assertEquals(0, r.inflightBytes());
    }

    @Test
    void zeroByteMessage() throws Exception {
        Reassembler r = new Reassembler();
        assertArrayEquals(new byte[0], push(r, 0, 0, 1, new byte[0], 0));
    }
}
