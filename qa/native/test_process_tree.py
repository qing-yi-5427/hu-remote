import sys
import unittest


@unittest.skipUnless(sys.platform == "win32", "Windows PDH")
class GpuCounters(unittest.TestCase):
    def test_aggregate_by_adapter_and_engine_before_peak(self):
        from process_tree import gpu_load

        usage = gpu_load(
            {
                "pid_43_luid_A_phys_0_eng_1_engtype_3D": 13,
                "pid_17_luid_A_phys_0_eng_1_engtype_3D": 7,
                "pid_430_luid_A_phys_0_eng_1_engtype_3D": 8,
                "pid_43_luid_A_phys_0_eng_9_engtype_3D": 10,
                "pid_43_luid_B_phys_0_eng_1_engtype_3D": 8,
                "pid_17_luid_A_phys_0_eng_3_engtype_VideoDecode": 21,
                "pid_12_luid_A_phys_0_eng_3_engtype_VideoDecode": 33,
                "unrelated": 60,
            },
            ("pid_43_", "pid_17_"),
        )
        self.assertEqual(usage["gpu_3D_pct"], 20)
        self.assertEqual(usage["host_gpu_3D_pct"], 28)
        self.assertEqual(usage["background_gpu_3D_pct"], 8)
        self.assertEqual(usage["host_gpu_VideoDecode_pct"], 54)
        self.assertEqual(usage["gpu_VideoDecode_pct"], 21)

    def test_unobserved_is_not_zero(self):
        from process_tree import gpu_load

        self.assertEqual(gpu_load({}, ("pid_17_",)), {})
        usage = gpu_load({"pid_5_luid_A_phys_0_eng_1_engtype_3D": 2}, ("pid_17_",))
        self.assertNotIn("gpu_3D_pct", usage)


if __name__ == "__main__":
    unittest.main()
