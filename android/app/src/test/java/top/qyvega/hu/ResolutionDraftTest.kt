package top.qyvega.hu

import org.junit.Test

class ResolutionDraftTest {
    @Test fun reopeningProfilesKeepsTheirExactSizeAndScale() {
        for (spec in listOf("window", "window@auto", "window@1", "window@2", "window@logical",
                "3840x2160@1", "3840x2160@2", "1280X800", "2560x1440@1")) {
            val draft = ResolutionDraft(spec)
            check(draft.value(true) == spec && draft.value(false) == spec)
        }
        val old = ResolutionDraft("1280x800")
        check(old.retina)
        old.size = "1440x900"
        check(old.value(true) == "1440x900@2")
        old.retina = false
        check(old.value(true) == "1440x900@1")
    }

    @Test fun switchingModesNeverSavesAnIncompleteDraft() {
        check(ResolutionDraft("000x720@2").value(true) == null)
        val draft = ResolutionDraft("window@auto")
        draft.selected = "custom"
        for (invalid in listOf("x480","799x478","801x601","7680x4320")) {
            draft.size = invalid
            check(draft.value(true) == null)
            check(draft.value(false) == "window@auto")
        }
        draft.selected = "3840x2160@1"
        check(draft.value(true) == "3840x2160@1")
        draft.selected = "custom"
        draft.size = "1920x1080"
        check(draft.value(true) == "1920x1080@1")
    }
}
