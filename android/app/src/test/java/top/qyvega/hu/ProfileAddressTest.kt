package top.qyvega.hu

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ProfileAddressTest {
    @Test fun typingAndPastingMixedWidthAddressesProduceTheSameText() {
        val examples = mapOf(
            "127。0。0。1" to "127.0.0.1",
            "１９２｡１６８．0。42" to "192.168.0.42",
            "Ｍａｃ－１。ｌｏｃａｌ｡" to "Mac-1.local.",
            "［ＦＥ８０：：１％ｗｌａｎ０］" to "[FE80::1%wlan0]",
            "０２：ａＢ：３４：５６：７８：９０" to "02:aB:34:56:78:90",
        )
        for ((raw,expected) in examples) {
            assertEquals(expected,addressText(raw))
            assertEquals(expected,raw.map { addressText(it.toString()) }.joinToString(""))
            assertEquals(raw.length,expected.length)
            assertEquals(expected,addressText(expected))
        }
    }

    @Test fun onlyAsciiWidthAndTheTwoIdeographicStopsAreFolded() {
        val ascii = (33..126).map { it.toChar() }.joinToString("")
        assertEquals(ascii,addressText(ascii.map { it + 0xfee0 }.joinToString("")))
        val untouched = "　 家庭東京한글École e\u0301 ①² Å ﬃ ０\u200b😀\t\n"
        assertEquals(untouched.replace('０','0'),addressText(untouched))
        assertEquals("主机.école.台北.",hostText("主机。école．台北｡"))
    }

    @Test fun screenSharingAddressesReuseHostRulesAndDistinguishOmittedPorts() {
        assertEquals("Mac.local" to null,screenSharingAddress("VnC://Mac.local"))
        assertEquals("主机.local" to 5900,screenSharingAddress("ｖｎｃ：／／主机。local：０５９００／"))
        assertEquals("192.0.2.1" to 1,screenSharingAddress("192.0.2.1:1"))
        assertEquals("fe80::1%wlan0" to 22,screenSharingAddress("vnc://[fe80::1%wlan0]:00022/"))
        assertEquals("::1" to null,screenSharingAddress("vnc://[::1]/"))
        assertEquals("::1" to 65535,screenSharingAddress("[::1]:65535"))
        for (host in listOf("Mac.local","[::1]","2001:db8::1:5900")) {
            assertTrue(validHost(host))
            assertEquals(null,screenSharingAddress(host))
        }
    }

    @Test fun malformedOrCredentialedAddressesStayInvalidWithoutPartialImport() {
        for (raw in listOf("vnc://","vnc://:5900","vnc://user@mac","vnc://user:pass@mac:5900",
            "vnc://mac//","vnc://mac:5900/path","vnc://mac?x","vnc://mac/#top","vnc://mac\n",
            " mac:1","vnc://mac:\t1","vnc://::1","vnc://[mac]","[::1]x:5","ssh://mac:5",
            "mac:1/","mac:","mac:0","mac:65536","mac:+1","mac:000001","mac:5:6")) {
            assertEquals(raw,null,screenSharingAddress(raw))
            assertFalse(raw,validHost(raw))
        }
    }

    @Test fun numericAddressesMustBeUnambiguousDottedQuads() {
        for (ip in listOf("127。0。0。1","0.0.0.0","10.0.0.21","192.168.100.250","255.255.255.255")) {
            assertTrue(ip,validHost(ip))
        }
        for (ip in listOf("127.0.1","127。1","２５６｡1.1.1","1.2.3.999","1.2.3.4.5",
            "127.0.0.1.","1..2.3","1.2.3.",".1.2.3","010.0.0.1","2130706433","０００１.2.3.4")) {
            assertFalse(ip,validHost(ip))
        }
    }

    @Test fun namesRetainNumericLabelsUnicodeAndBonjourRootDots() {
        for (name in listOf("localhost","123.local","127.0.1.example","Ｍａｃ－２。local｡",
            "MacBook.local.","_rfb._tcp.local.","主机.local","école.example","xn--bcher-kva.example")) {
            assertTrue(name,validHost(name))
        }
        for (name in listOf("","-mac.local","a.-mac","mac-.local","mac..local","mac.local..",
            "a".repeat(64)+".local","mac。local｡｡","mac.local:5900","ssh://mac","user＠mac")) {
            assertFalse(name,validHost(name))
        }
    }

    @Test fun ipv6AllowsExactlyOneBracketPairAndAValidLiteralWithOptionalScope() {
        for (ip in listOf("::","::1","fe80::1%wlan0","fe80::1%6","fe80::1%eth0.10",
            "2001:db8:1:2:3:4:5:6","::ffff:127.0.0.1","2001:db8:1:2:3:4:192.0.2.1")) {
            assertTrue(ip,validHost(ip))
            assertTrue(ip,validHost("[$ip]"))
            assertEquals(ip,hostText("[$ip]"))
        }
        assertEquals("fe80::1%wlan0",hostText("［ｆｅ８０：：１％ｗｌａｎ０］"))
        assertEquals("::ffff:192.0.2.1",hostText("［：：ｆｆｆｆ：１９２。０。２｡１］"))
        for (bad in listOf("[]","[mac.local]","[127.0.0.1]","[[::1]]","[::1","::1]","[::1]:5900",
            "1:2:3:4:5:6:7","1:2:3:4:5:6:7:8::","1::2::3",":::",":123::",":::1",
            "::abcdef","::ffff:127.1","::ffff:256.0.0.1","fe80::1%","fe80::1%0","fe80::1%4294967296",
            "fe80::1%wlan0%6","fe80::1%wlan 0","[::zz]")) {
            assertEquals(bad,hostText(bad))
            assertFalse(bad,validHost(bad))
        }
    }

    @Test fun spacesAndInvalidCharactersNeverDisappearOrTriggerSshDefault() {
        val primary = Profile(host="main.local",ssh=true)
        assertEquals("main.local",primary.tunnelHost)
        for (raw in listOf(" ","\u3000","\t","[]"," 127。0。0。1","mac.local ","127.0.\u200b0.1",
            "mac\nlocal","［：：１］ ","host／path","192，168，0，1")) {
            val value = hostText(raw)
            assertEquals(raw.length,value.length)
            assertEquals(value,primary.copy(sshHost=value).tunnelHost)
            assertFalse(raw,validHost(value))
        }
    }

    @Test fun wakeAddressFoldsOnlyRecognizedWidthsAndKeepsPacketValidation() {
        val packet = wakePacket("02:ab:34:56:78:90")
        assertEquals(102,packet.size)
        for (mac in listOf("０２：Ａｂ：３４：５６：７８：９０","０２－ＡＢ－３４－５６－７８－９０","02aB34567890")) {
            assertArrayEquals(packet,wakePacket(mac))
        }
        for (bad in listOf(" 02:ab:34:56:78:90","02:ab:34:56:78:90　","02:ab:34:56:7g:90",
            "０２：ＡＢ：３４： ５６：７８：９０","００：００：００：００：００：００","０１：２３：４５：６７：８９：ＡＢ")) {
            assertTrue(bad,runCatching { wakePacket(bad) }.isFailure)
        }
    }
}
