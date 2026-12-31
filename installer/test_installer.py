"""Safety checks on the installer source. Never launch Setup or the uninstaller."""

import re
import unittest
from pathlib import Path


SCRIPT = Path(__file__).with_name("snip.iss").read_text(encoding="utf-8")


class InstallerTests(unittest.TestCase):
    def test_setup_fixes_the_selected_log_even_after_an_elevated_install(self):
        setup = SCRIPT.split("\n[Setup]\n", 1)[1].split("\n[InstallDelete]", 1)[0].splitlines()
        self.assertIn("PrivilegesRequired=lowest", setup)
        self.assertIn("UninstallDisplayName=Facet", setup)
        self.assertNotIn("UninstallLogMode=overwrite", setup)
        self.assertNotIn("UninstallLogMode=new", setup)
        step = SCRIPT.split("procedure CurStepChanged(", 1)[1].split("\nend;", 1)[0]
        self.assertRegex(step, r"if CurStep = ssPostInstall then\s+PreparePerUserUninstall\(\);")
        prepare = SCRIPT.split("procedure PreparePerUserUninstall()", 1)[1].split("\nend;", 1)[0]
        self.assertIn("ChangeFileExt(ExpandConstant('{uninstallexe}'), '.dat')", prepare)
        self.assertNotIn("HandElevated", prepare)
        self.assertNotIn("Exec(", prepare)
        order = ["OpenPayload(Name, $C0000000, 0, 0, 3, $200000, 0)", "RepairUninstallHeader(Handle, Name",
                 "CloseHandle(Handle)", "except", "Log("]
        offsets = [prepare.index(op) for op in order]
        self.assertEqual(offsets, sorted(offsets))

    def test_log_repair_failure_preserves_the_committed_setup_result(self):
        events = [line for line in SCRIPT.splitlines() if "GetCustomSetupExitCode" in line]
        self.assertEqual(events, [])
        prepare = SCRIPT.split("procedure PreparePerUserUninstall()", 1)[1].split("\nend;", 1)[0]
        failure = prepare.split("except", 1)[1]
        self.assertRegex(failure, r"Log\(.*GetExceptionMessage\(\)")
        self.assertNotRegex(failure, "Abort|RaiseException")

    def test_only_a_known_mark_can_warn_an_interactive_user(self):
        prepare = SCRIPT.split("procedure PreparePerUserUninstall()", 1)[1].split("\nend;", 1)[0]
        self.assertRegex(prepare, r"Marked := False;\s+try")
        self.assertIn("RepairUninstallHeader(Handle, Name, Marked)", prepare)
        self.assertRegex(prepare, r"if Marked and not WizardSilent\(\) then\s+MsgBox\(UninstallWarning, mbInformation, MB_OK\);")
        self.assertEqual(prepare.count("MsgBox("), 1)
        self.assertIn("could not finish preparing the uninstaller", SCRIPT)
        self.assertIn("run Facet Setup again without administrator rights", SCRIPT)

    def test_clear_log_needs_no_write_even_at_an_unusual_path(self):
        repair = SCRIPT.split("procedure RepairUninstallHeader(", 1)[1].split("\nend;", 1)[0]
        self.assertRegex(repair, r"Marked := \(Flags and \$41\) <> 0;\s+if not Marked then Exit;")
        for action in ("Info.Links <> 1", "FinalLogPath(", "WriteLogHeader("):
            self.assertLess(repair.index("if not Marked then Exit;"), repair.index(action))

    def test_failed_write_or_verification_restores_original_on_the_same_handle(self):
        repair = SCRIPT.split("procedure RepairUninstallHeader(", 1)[1].split("\nend;", 1)[0]
        self.assertIn("Original := Header;", repair)
        self.assertLess(repair.index("Original := Header;"), repair.index("Header[332] :="))
        self.assertRegex(repair, r"try\s+WriteLogHeader\(Handle, Header\);\s+except")
        recovery = repair.split("except", 1)[1]
        self.assertIn("WriteLogHeader(Handle, Original)", recovery)
        self.assertNotIn("OpenPayload(", recovery)
        self.assertIn("RaiseException(", recovery)

    def test_header_changes_check_and_restore_stay_exactly_as_reviewed(self):
        # The steps that can damage an uninstaller. Change them only together with a new
        # run of the removal cases in .github/scripts/test-update.ps1.
        repair = SCRIPT.split("procedure RepairUninstallHeader(", 1)[1].split("\nend;", 1)[0]
        self.assertEqual(" ".join(repair.split("Original := Header;", 1)[1].split()), (
            "Header[332] := Flags and $BE; CRC := HeaderCRC(Header); "
            "for I := 444 to 447 do begin Header[I] := CRC and $FF; CRC := CRC shr 8; end; "
            "try WriteLogHeader(Handle, Header); except Failure := GetExceptionMessage(); "
            "try WriteLogHeader(Handle, Original); Failure := Failure + '. Restored original uninstall header.'; "
            "except Failure := Failure + '. Could not restore original uninstall header: ' + GetExceptionMessage(); end; "
            "RaiseException(Failure); end; Log('Cleared uninstall privilege flags for per-user Facet.');"))
        write = SCRIPT.split("procedure WriteLogHeader(", 1)[1].split("\nend;", 1)[0]
        self.assertEqual(" ".join(write.split("operation. }", 1)[1].split()), (
            "if SeekLog(Handle, 0, 0, 0) <> 0 then RaiseException('Uninstall log seek failed'); "
            "if not WriteLog(Handle, Header, 448, Count, 0) then RaiseException('Uninstall log write failed'); "
            "if Count <> 448 then RaiseException('Short uninstall log write'); "
            "if not FlushFileBuffers(Handle) then RaiseException('Uninstall log flush failed'); "
            "ReadLogHeader(Handle, Check); "
            "for I := 0 to 447 do if Check[I] <> Header[I] then RaiseException('Uninstall log verification failed');"))

    def test_only_the_per_user_facet_header_can_lose_privilege_flags(self):
        self.assertIn("#if Ver != EncodeVer(6, 7, 4)", SCRIPT.split("[Setup]", 1)[0].splitlines())
        repair = SCRIPT.split("procedure RepairUninstallHeader(", 1)[1].split("\nend;", 1)[0]
        # 6.7.4 TUninstallLogHeader, with zero-based byte offsets.
        self.assertIn("LogID = 'Inno Setup Uninstall Log (b) 64-bit';", SCRIPT)
        self.assertIn("FacetID = '{B442F59C-7CA6-4B9E-86FF-1ABAFE01D65C}';", SCRIPT)
        for field in ("not HeaderMatches(Header, 0, LogID)", "not HeaderMatches(Header, 64, FacetID)",
                      "HeaderDWord(Header, 320) <> 1054", "HeaderDWord(Header, 328) <> Info.SizeLow",
                      "(Flags and $80) <> 0", "(Flags and $02) <> 0", "Info.Attributes and $410",
                      "not PathSame(Copy(Path, 1, Count), Name)", "HeaderDWord(Header, 444) <> HeaderCRC(Header)"):
            self.assertLess(repair.index(field), repair.index("Header[332] :="))
        order = ["ReadLogHeader(Handle, Header)", "Flags := Header[332]", "if not Marked then Exit",
                 "Info.Links <> 1", "Header[332] := Flags and $BE", "CRC := HeaderCRC(Header)",
                 "WriteLogHeader(Handle, Header)"]
        offsets = [repair.index(op) for op in order]
        self.assertEqual(offsets, sorted(offsets))
        write = SCRIPT.split("procedure WriteLogHeader(", 1)[1].split("\nend;", 1)[0]
        order = ["SeekLog(Handle", "WriteLog(Handle, Header, 448", "FlushFileBuffers(",
                 "ReadLogHeader(Handle, Check)", "Check[I] <> Header[I]"]
        offsets = [write.index(op) for op in order]
        self.assertEqual(offsets, sorted(offsets))
        self.assertEqual(write.count("WriteLog("), 1)

    def test_hand_elevated_uninstall_still_stops_before_cleanup(self):
        init = SCRIPT.split("function InitializeUninstall()", 1)[1].split("\nend;", 1)[0]
        self.assertIn("Result := not HandElevated();", init)
        self.assertNotIn("Exec(", init)
        self.assertNotIn("Result := True", init)
        self.assertIn("if not UninstallSilent() then", init)
        self.assertIn("run Facet Setup again", init)

    def test_setup_cannot_publish_just_a_prefix_of_the_payload(self):
        # A lock or process death at any boundary used to leave this prefix new.
        files = [line for line in SCRIPT.splitlines() if line.startswith("Source:")]
        names = [line.split('";')[0].rsplit("\\", 1)[1] for line in files]
        self.assertEqual(len(names), 9)
        for line in files:
            self.assertIn("onlyifdoesntexist", line)
        manifest = SCRIPT.split("Payload := [", 1)[1].split("];", 1)[0]
        self.assertEqual(re.findall(r"'([^']+)'", manifest), names)
        self.assertEqual(names[:2], ["facet.exe", "facet-ui.exe"])
        step = SCRIPT.split("procedure CurStepChanged(", 1)[1].split("\nend;", 1)[0]
        self.assertRegex(step, r"if CurStep = ssInstall then\s+ReplacePayload\(\);")
        swap = SCRIPT.split("procedure ReplacePayload()", 1)[1].split("\nend;", 1)[0]
        operations = ["CreateDir(", "ExtractTemporaryFile(", "FileSize64(", "GetSpaceOnDisk64(",
                      "CopyFile(", "FlushStaged(", "GetSHA256OfFile(", "DeleteFile(Temp)",
                      "CheckUninstallLogs(", "MovePayload(Dir + Payload[I]",
                      "'.old'", "downto 0", "MovePayload(Work", "Failure := GetExceptionMessage();",
                      "if not RecoverPayload() or NeedsRepair then", "RaiseException(RecoveryMessage)",
                      "if Failure <> '' then RaiseException(Failure);"]
        offsets = [swap.index(op) for op in operations]
        self.assertEqual(offsets, sorted(offsets))
        self.assertIn("RestartOnFailure := False;", swap)

    def test_interrupted_swap_is_recovered_before_using_any_installed_program(self):
        recovery = SCRIPT.split("function RecoverPayload(", 1)[1].split("\nend;", 1)[0]
        self.assertIn("not Present(Dir + Payload[0]) then", recovery)
        order = ["for I := 0 to", "GuardFile(Dest)", "MovePayload(Dest,",
                 "CloseHandle(Guard)", "if not NeedsRepair then", "downto 0", "MovePayload(Saved"]
        offsets = [recovery.index(op) for op in order]
        self.assertEqual(offsets, sorted(offsets))
        # A partial staging directory alone must never retire a live file.
        self.assertIn("Recorded := Present(Saved + '.old') or ((I <> 0) and DirExists(Saved + '.absent'));", recovery)
        self.assertIn("if Recorded and Present(Dest) then", recovery)
        self.assertNotIn("DelTree", recovery)
        prepare = SCRIPT.split("function PrepareToInstall(", 1)[1].split("\nend;", 1)[0]
        self.assertLess(prepare.index("RecoverPayload("), prepare.index("RunUpdater("))
        uninstall = SCRIPT.split("usUninstall:", 1)[1]
        self.assertLess(uninstall.index("RecoverPayload("), uninstall.index("StopUpdater("))

    def test_running_images_block_retirement_and_leftovers_do_not_undo_publication(self):
        manifest = SCRIPT.split("Payload := [", 1)[1].split("];", 1)[0]
        self.assertEqual([i for i, name in enumerate(re.findall(r"'([^']+)'", manifest))
                          if name.endswith(".exe")], list(range(4)))
        swap = SCRIPT.split("procedure ReplacePayload()", 1)[1].split("\nend;", 1)[0]
        # Six-file releases omit the updater and both models. Every absence
        # and every held handle must be settled before the first retirement.
        loop = "for I := 0 to GetArrayLength(Payload) - 1 do"
        self.assertIn("SetArrayLength(Guards, GetArrayLength(Payload))", swap)
        guarded = swap.split("SetArrayLength(Guards,", 1)[1]
        preflight, retire = guarded.split(loop)[1:3]
        self.assertIn("Guards[I] := GuardFile(Dir + Payload[I])", preflight)
        self.assertIn("CreateDir(Work + Payload[I] + '.absent')", preflight)
        self.assertNotIn("MovePayload(", preflight)
        self.assertIn("if Guards[I] <> 0 then MovePayload(", retire)
        operations = ["Guards[I] := GuardFile(", "MovePayload(Dir + Payload[I]",
                      "CloseHandle(Guards[I])", "MovePayload(Work"]
        offsets = [swap.index(op) for op in operations]
        self.assertEqual(offsets, sorted(offsets))
        guard = SCRIPT.split("function GuardFile(", 1)[1].split("\nend;", 1)[0]
        self.assertIn("$40000000, 4,", guard)
        self.assertIn("$10000, 4,", guard)
        self.assertIn("ExtractFileName(Name)", guard)
        self.assertIn("run Facet Setup again", guard)
        recovery = SCRIPT.split("function RecoverPayload(", 1)[1].split("\nend;", 1)[0]
        self.assertLess(recovery.index("MovePayload(Saved"), recovery.index("Result := True;"))
        self.assertLess(recovery.index("Result := True;"), recovery.index("SweepStages(Dir, False)"))
        for name in ("function EmptyStage(", "function SweepStages("):
            self.assertNotIn("DelTree", SCRIPT.split(name, 1)[1].split("\nend;", 1)[0])

    def test_existing_uninstall_logs_need_exclusive_read_write_before_retirement(self):
        logs = SCRIPT.split("procedure CheckUninstallLogs(", 1)[1].split("\nend;", 1)[0]
        self.assertIn("unins???.dat", logs)
        self.assertIn("CloseHandle(GuardFile(Dir + Entry.Name))", logs)
        guard = SCRIPT.split("function GuardFile(", 1)[1].split("\nend;", 1)[0]
        self.assertIn("$C0000000, 0, 0, 3", guard)

    def test_failed_restore_cannot_authorize_launching_incomplete_helpers(self):
        prepare = SCRIPT.split("function PrepareToInstall(", 1)[1].split("\nend;", 1)[0]
        self.assertLess(prepare.index("if NeedsRepair then"), prepare.index("RunUpdater("))
        self.assertIn("RestartOnFailure := False;", prepare)
        self.assertIn("if not RecoverPayload() or NeedsRepair then", SCRIPT.split("usUninstall:", 1)[1])
        self.assertIn("Existing := NeedsRepair;", SCRIPT)
        swap = SCRIPT.split("procedure ReplacePayload()", 1)[1].split("\nend;", 1)[0]
        # Only a folder without one original can be emptied before the new set is live.
        self.assertIn("(not Disposable(Dir, Work) or not EmptyStage(Work))", swap)
        self.assertNotIn("SweepStages(", swap)
        self.assertLess(swap.index("MovePayload(Dir + StageFolder"), swap.index("ExtractTemporaryFile("))
        recovery = SCRIPT.split("function RecoverPayload(", 1)[1].split("\nend;", 1)[0]
        self.assertRegex(recovery, r"if not Recorded and \(not Present\(Dest\) or not Present\(Saved \+ '\.new'\)\) then\s+NeedsRepair := True;")
        self.assertIn("Another Facet Setup is running.", SCRIPT)
        self.assertLess(recovery.index("if NeedsRepair then Exit;"), recovery.index("SweepStages("))
        self.assertIn("if SweepStages(Dir, False) and not FileExists(Dir + Payload[0]) then NeedsRepair := True;", recovery)
        self.assertIn("Entry.Attributes and $410", SCRIPT.split("function SweepStages(", 1)[1].split("\nend;", 1)[0])
        self.assertIn("'.saved-'", SCRIPT)

    def test_cancel_cannot_split_the_swap_from_the_apps_entry(self):
        self.assertIn("AllowCancelDuringInstall=no", SCRIPT.split("\n[InstallDelete]", 1)[0].splitlines())

    def test_saved_stages_are_cleaned_up_even_without_an_active_stage(self):
        # Otherwise a leftover backup folder stays behind after removal.
        sweep = SCRIPT.split("function SweepStages(", 1)[1].split("\nend;", 1)[0]
        self.assertIn("if Removed or (FileExists(Dir + Payload[0]) and Disposable(Dir, Work)) then", sweep)
        removed = SCRIPT.split("usPostUninstall:", 1)[1]
        self.assertLess(removed.index("SweepStages(ExpandConstant('{app}\\'), True);"), removed.index("RemoveDir(ExpandConstant('{app}'))"))

    def test_saved_originals_wait_for_the_files_every_release_has(self):
        # 0.1.0 to 0.6.1 shipped only these six. Later releases added the updater and both models.
        shared = SCRIPT.split("Shared := [", 1)[1].split("];", 1)[0]
        self.assertEqual(re.findall(r"'([^']+)'", shared), ["facet.exe", "facet-ui.exe", "facet-video.exe",
                                                            "THIRD-PARTY.txt", "LICENSE-MIT", "LICENSE-APACHE"])

    def test_only_a_proven_custom_folder_is_used_and_it_is_proven_again_before_any_change(self):
        # test_markers.py runs the proof itself.
        self.assertIn("DefaultDirName={code:InstallDir}", SCRIPT.split("\n[InstallDelete]", 1)[0].splitlines())
        choice = SCRIPT.split("function InstallDir(", 1)[1].split("\nend;", 1)[0]
        self.assertEqual(choice.count("Result := PreviousDir"), 1)
        self.assertRegex(choice, r"Followed := HoldsFacet\(PreviousDir\);\s+if Followed then\s+Result := PreviousDir\s")
        # The usual folder needs no proof, so an ordinary update reads nothing more than before.
        self.assertLess(choice.index("PathSame(PreviousDir, Result)"), choice.index("HoldsFacet("))
        prepare = SCRIPT.split("function PrepareToInstall(", 1)[1].split("\nend;", 1)[0]
        self.assertRegex(prepare, r"Result := ChangedMessage;\s+if FolderChanged\(\) then Exit;")
        self.assertLess(prepare.index("FolderChanged("), prepare.index("RecoverPayload("))
        swap = SCRIPT.split("procedure ReplacePayload()", 1)[1].split("\nend;", 1)[0]
        self.assertLess(swap.index("if FolderChanged() then RaiseException(ChangedMessage);"), swap.index("{app}"))
        # Again once everything is unpacked, before the first installed file is taken.
        again = swap.rindex("if FolderChanged() then RaiseException(ChangedMessage);")
        self.assertLess(swap.index("ExtractTemporaryFile("), swap.index("WaitForPrograms("))
        self.assertLess(swap.index("WaitForPrograms("), swap.index("CheckUninstallLogs("))
        self.assertLess(swap.index("CheckUninstallLogs("), again)
        self.assertLess(again, swap.index("GuardFile("))

    def test_restart_requires_a_known_complete_installation(self):
        failed = SCRIPT.split("procedure DeinitializeSetup()", 1)[1].split("\nend;", 1)[0]
        self.assertIn("not RestartOnFailure or CheckForMutexes('{#CoreMutex}')", failed)
        self.assertLess(failed.index("if (FileAttributes("), failed.index("Exec("))
        self.assertLess(failed.index("if Followed and not IsFacet(ExpandConstant('{app}\\facet.exe')) then Exit;"),
                        failed.index("Exec("))

    def test_relaunch_is_an_ordinary_silent_upgrade_after_a_safe_quit(self):
        for line in SCRIPT.splitlines():
            if line.startswith(("Source:", 'Name: "{autoprograms}\\Facet"')):
                self.assertNotIn("Check:", line)
        for name in ("facet-update.exe", "text-find.onnx", "text-read.onnx"):
            self.assertIn(f'Source: "{{#FilesDir}}\\{name}"; DestDir: "{{app}}"; Flags: ignoreversion', SCRIPT)
        self.assertIn('Filename: "{app}\\facet.exe"; Parameters: "{code:StartParameters}"; '
                      'Flags: nowait runasoriginaluser; Check: not HandElevated', SCRIPT.splitlines())
        self.assertIn("WizardSilent", SCRIPT)
        self.assertIn("'/RELAUNCH'", SCRIPT)
        setup = SCRIPT.split("function InitializeSetup()", 1)[1].split("\nend;", 1)[0]
        self.assertIn("not IsAdmin()", setup)
        self.assertIn("and NewerThanInstalled()", setup)
        self.assertIn("ComparePackedVersion(After, Before) > 0",
                      SCRIPT.split("function NewerThanInstalled(", 1)[1].split("\nend;", 1)[0])
        prepare = SCRIPT.split("function PrepareToInstall(", 1)[1].split("\nend;", 1)[0]
        # Another session can finish a newer update between InitializeSetup and the folder's mutex.
        self.assertLess(prepare.index("RecoverPayload("), prepare.index("or not NewerThanInstalled()) then Exit;"))
        self.assertLess(prepare.index("or not NewerThanInstalled()) then Exit;"), prepare.index("RunUpdater("))
        update = prepare.split("\n  else\n", 1)[0]
        self.assertIn("Prepared := RunUpdater('prepare') = 0;", update)
        self.assertLess(update.index("RunUpdater('prepare')"), update.index("WaitForExit('{#CoreMutex}')"))
        self.assertIn("not Prepared", update)
        self.assertIn("snip-instance-snip-ui", update)
        # The window drain must be shared by both update paths.
        self.assertRegex(prepare, r"\n  end;\s*(?:\{[^}]*\}\s*)?if CheckForMutexes\('Local\\snip-instance-snip-ui'\) then")
        self.assertIn("'uninstall'", prepare)
        self.assertNotIn("QuitCore()", update)
        self.assertIn("snip-instance-snip-video", update)

    def test_only_a_successful_update_with_the_original_window_open_reopens_home(self):
        parameters = SCRIPT.split("function StartParameters(", 1)[1].split("\nend;", 1)[0]
        self.assertRegex(parameters, r"Result := '';\s+if Relaunch and ReopenWindow then\s+"
                                     r"Result := '--after-update=\{#AppVersion\}';$")
        prepare = SCRIPT.split("function PrepareToInstall(", 1)[1].split("\nend;", 1)[0]
        update, manual = prepare.split("\n  else\n", 1)
        self.assertIn("ReopenWindow := False;", update)
        self.assertIn("WindowProcess := StrToIntDef(GetEnv('FACET_INSTALL_UI'), 0);", update)
        self.assertRegex(update, r"if WindowProcess > 0 then\s+"
                                 r"ReopenWindow := CheckForMutexes\('Local\\Facet-Install-Window-\{#AppVersion\}-'"
                                 r"\s+\+ IntToStr\(WindowProcess\)\);")
        self.assertLess(update.index("ReopenWindow := CheckForMutexes"), prepare.index("'uninstall'"))
        self.assertNotIn("ReopenWindow", manual)
        failed = SCRIPT.split("procedure DeinitializeSetup()", 1)[1].split("\nend;", 1)[0]
        self.assertIn("Exec(ExpandConstant('{app}\\facet.exe'), '', '', SW_SHOW, ewNoWait, Code);", failed)

    def test_manual_setup_needs_a_safe_quit_and_no_open_clip(self):
        prepare = SCRIPT.split("function PrepareToInstall(", 1)[1].split("\nend;", 1)[0]
        manual = prepare.split("\n  else\n", 1)[1]
        self.assertEqual(manual.count("QuitCore()"), 1)
        self.assertRegex(manual, r"if LegacyCore\(\) then\s+QuitCore\(\)\s+else if "
                         r"\(RunUpdater\('prepare'\) <> 0\) or not WaitForExit\('\{#CoreMutex\}'\) then\s+Exit;")
        # A clip can outlive Core, even when no Core was running to begin with.
        self.assertRegex(manual, r"end;\s+if CheckForMutexes\('Local\\snip-instance-snip-video'\) then\s+Exit;\s+end;")
        ui = manual.split("if CheckForMutexes('Local\\snip-instance-snip-ui') then", 1)[1]
        self.assertLess(ui.index("HandElevated()"), ui.index("'uninstall'"))
        self.assertRegex(ui, r"'uninstall'.*?\s+ewWaitUntilTerminated, Code\) or \(Code <> 0\)")
        self.assertRegex(ui, r"if not WaitForExit\('Local\\snip-instance-snip-ui'\) then\s+Exit;\s+end;\s+Result := '';")
        legacy = SCRIPT.split("function LegacyCore()", 1)[1].split("\nend;", 1)[0]
        self.assertIn("RegQueryStringValue(HKA, UninstallKey, 'DisplayVersion', Version)", legacy)
        self.assertIn("StrToVersion('0.6.1', Last)", legacy)
        self.assertIn("ComparePackedVersion(Installed, Last) <= 0", legacy)
        # The trial also says 0.6.1, but shipped the helper and models.
        for name in ("facet-update.exe", "text-find.onnx", "text-read.onnx"):
            self.assertIn(f"and not FileExists(Dir + '{name}')", legacy)

    def test_offline_uninstall_does_not_launch_updater_and_cleans_only_known_files(self):
        stop = SCRIPT.split("function StopUpdater()", 1)[1].split("\nend;", 1)[0]
        self.assertRegex(stop, r"if CheckForMutexes\('\{#UpdateMutex\}'\) then\s+if \(RunUpdater\('cancel'\) <> 0\)")
        steps = SCRIPT.split("usUninstall:", 1)[1]
        self.assertLess(steps.index("StopUpdater()"), steps.index("RunCleanup(Code)"))
        self.assertLess(steps.index("DeleteUpdates()"), steps.index("if DeleteSettings then"))
        cleanup = SCRIPT.split("procedure DeleteUpdates()", 1)[1].split("\nend;", 1)[0]
        self.assertNotIn("DelTree", cleanup)
        for name in ("setup.exe", "facet-update-package.exe", "offer.json", "state.json", "checked", "pending", "state.tmp", "update.lock"):
            self.assertIn(f"DeleteFile(Dir + '\\{name}')", cleanup)

    def test_a_worker_in_another_session_can_still_block_removal(self):
        stop = SCRIPT.split("function StopUpdater()", 1)[1].split("\nend;", 1)[0]
        self.assertIn("Lock := Dir + '\\update.lock';", stop)
        self.assertIn("not FileExists(Lock) or DeleteFile(Lock)", stop)
        self.assertLess(stop.index("RunUpdater('cancel')"), stop.index("DeleteFile(Lock)"))

    def test_unattended_cleanup_and_quit_refusal_are_handled_before_removal(self):
        cleanup = SCRIPT.split("function RunCleanup(", 1)[1].split("\nend;", 1)[0]
        self.assertRegex(cleanup, r"if UninstallSilent\(\) then\s+Args := Args \+ ' --silent';")
        self.assertIn("Exec(Exe, Args,", cleanup)
        failure = SCRIPT.split("usUninstall:", 1)[1].split("usPostUninstall:", 1)[0]
        self.assertRegex(failure, r"if not UninstallSilent\(\) then\s+case Code of")
        self.assertIn("11: MsgBox(", failure)
        self.assertIn("12: MsgBox(", failure)
        self.assertNotIn("three minutes", failure)
        self.assertRegex(failure, r"end;\s+Abort;")

    def test_only_the_previous_installations_home_shortcut_is_removed(self):
        shortcut = r'{autoprograms}\snip.lnk'
        entries = [line for line in SCRIPT.splitlines() if line.startswith("Type:") and shortcut in line]
        self.assertEqual(entries, [f'Type: files; Name: "{shortcut}"; Check: IsLegacyShortcut'])
        check = SCRIPT.split("function IsLegacyShortcut(", 1)[1].split("\nend;", 1)[0]
        self.assertIn("if HandElevated() or not HasLegacyDir() then", check)
        self.assertIn(f"Link := Shell.CreateShortcut(ExpandConstant('{shortcut}'));", check)
        self.assertIn(r"PathSame(Link.TargetPath, AddBackslash(PreviousDir) + 'snip-ui.exe')", check)
        self.assertIn("SameText(Link.Arguments, 'home')", check)
        self.assertIn("except", check)
        self.assertNotIn("Result := True", check)

    def test_missing_core_cannot_authorize_deleting_the_journal(self):
        cleanup = SCRIPT.split("function RunCleanup(", 1)[1].split("\nend;", 1)[0]
        # A missing file, failed launch or cleanup error still blocks removal.
        # Only the warning about Open with can accompany a successful cleanup.
        self.assertRegex(cleanup, r"Result := False;\s+if not FileExists\(Exe\) then\s+Exit;")
        self.assertRegex(cleanup, r"if not Exec\(.*ewWaitUntilTerminated, Code\) then\s+begin")
        self.assertRegex(cleanup, r"Code := -1;\s+Exit;\s+end;\s+if Code = 13 then\s+Log\('.*Open with.*'\);\s+Result := \(Code = 0\) or \(Code = 13\);$")
        steps = SCRIPT.split("usUninstall:", 1)[1]
        failure, after = steps.split("usPostUninstall:", 1)
        self.assertIn("if not RunCleanup(", failure)
        self.assertIn("JournalDir()", failure)
        self.assertRegex(failure, r"Abort;\s+end;\s*$")
        self.assertNotIn("DeleteSettingsFolders()", failure)
        self.assertNotIn("DeleteDataFolders()", failure)
        self.assertIn("DeleteDataFolders()", after)


if __name__ == "__main__":
    unittest.main()
