// SPDX-License-Identifier: GPL-3.0-only

import { mount } from 'svelte';
import WorkspaceApp from './WorkspaceApp.svelte';

mount(WorkspaceApp, { target: document.querySelector('#app')! });
