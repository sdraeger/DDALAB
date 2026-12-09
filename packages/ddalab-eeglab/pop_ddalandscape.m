% POP_DDALANDSCAPE  Sweeps 2D ST delay pairs (tau1 < tau2) on a continuous dataset with `ddalab landscape`.
%
%   [EEG, com] = pop_ddalandscape(EEG);                     % asks for the parameters
%   [EEG, com] = pop_ddalandscape(EEG, 'key', value, ...);
%
% Keys, where an empty or omitted value means the ddalab default:
%   'channels'   channel indices, 1-based. Default every channel.
%   'wl'         window length in samples.
%   'ws'         window step in samples.
%   'delay_min'  smallest delay (tau) in samples. Default 1.
%   'delay_max'  largest delay (tau) in samples (at most delay_min + 60). Default 20.
%   'model'      model term indices, e.g. [1 2 10].
%   'dm'         model dimension.
%   'order'      polynomial order.
%   'reference'  re-reference mode: 'average', 'bipolar', 'laplacian', or path to a montage TSV.
%   'electrodes' path to an electrodes TSV for 'laplacian' reference.
%   'binary'     the ddalab executable. Default the DDALAB_CLI environment variable, else ddalab on the PATH.
%
% The result struct is stored in EEG.etc.dda_landscape.

function [EEG, com] = pop_ddalandscape(EEG, varargin)
com = '';
if nargin < 2
    ask = {'Channel indices (blank: all)' ''; 'Window length in samples (blank: default)' ''; ...
        'Window step in samples (blank: default)' ''; 'Min delay (blank: 1)' ''; ...
        'Max delay (blank: 20)' ''; 'Reference (average/bipolar/laplacian/TSV)' ''};
    uilist = cell(1, 2 * size(ask, 1));
    uilist(1:2:end) = cellfun(@(s) {'style' 'text' 'string' s}, ask(:, 1)', 'uniformoutput', false);
    uilist(2:2:end) = cellfun(@(s) {'style' 'edit' 'string' s}, ask(:, 2)', 'uniformoutput', false);
    res = inputgui('geometry', repmat({[2 1]}, 1, size(ask, 1)), 'uilist', uilist, 'title', 'DDALAB -- pop_ddalandscape()');
    if isempty(res), return; end
    numbers = @(s) sscanf(s, '%d')';
    varargin = {'channels', numbers(res{1}), 'wl', numbers(res{2}), 'ws', numbers(res{3}), ...
        'delay_min', numbers(res{4}), 'delay_max', numbers(res{5}), 'reference', strtrim(res{6})};
end
binary = getenv('DDALAB_CLI');
if isempty(binary), binary = 'ddalab'; end
g = finputcheck(varargin, {'channels' 'integer' [] []; 'wl' 'integer' [] []; 'ws' 'integer' [] []; ...
    'delay_min' 'integer' [] []; 'delay_max' 'integer' [] []; 'model' 'integer' [] []; ...
    'dm' 'integer' [] []; 'order' 'integer' [] []; 'reference' 'string' {} ''; ...
    'electrodes' 'string' {} ''; 'binary' 'string' {} binary}, 'pop_ddalandscape');
if ischar(g), error(g); end
if EEG.trials > 1
    error('pop_ddalandscape: DDALAB reads continuous data, and this dataset is epoched (%d trials)', EEG.trials);
end

folder = tempname;
mkdir(folder);
cleanup = onCleanup(@() rmdir(folder, 's'));
fid = fopen(fullfile(folder, 'dataset.fdt'), 'w', 'ieee-le');
fwrite(fid, eeg_getdatact(EEG), 'float32');
fclose(fid);
labels = arrayfun(@num2str, 1:EEG.nbchan, 'uniformoutput', false);
if isfield(EEG.chanlocs, 'labels'), labels = {EEG.chanlocs.labels}; end
S.EEG = struct('nbchan', EEG.nbchan, 'srate', EEG.srate, 'trials', 1, 'pnts', EEG.pnts, 'data', 'dataset.fdt', ...
    'chanlocs', struct('labels', labels));
save(fullfile(folder, 'dataset.set'), '-struct', 'S', '-v6');

flags = {'--channels', ' %d', g.channels - 1; '--wl', ' %d', g.wl; '--ws', ' %d', g.ws; ...
    '--delay-min', ' %d', g.delay_min; '--delay-max', ' %d', g.delay_max; ...
    '--model', ' %d', g.model; '--dm', ' %d', g.dm; '--order', ' %d', g.order};
args = '';
for k = find(~cellfun(@isempty, flags(:, 3)))'
    args = [args ' ' flags{k, 1} sprintf(flags{k, 2}, flags{k, 3})];
end
if ~isempty(g.reference)
    args = [args sprintf(' --reference "%s"', g.reference)];
end
if ~isempty(g.electrodes)
    args = [args sprintf(' --electrodes "%s"', g.electrodes)];
end
result = fullfile(folder, 'landscape.json');
[status, out] = system(sprintf('"%s" landscape --file "%s"%s --compact -o "%s"', g.binary, ...
    fullfile(folder, 'dataset.set'), args, result));
if status ~= 0
    error('pop_ddalandscape: ddalab failed (is it installed? see the ''binary'' key):\n%s', out);
end
EEG.etc.dda_landscape = jsondecode(fileread(result));
com = sprintf('EEG = pop_ddalandscape(EEG, %s);', vararg2str(varargin));
end
